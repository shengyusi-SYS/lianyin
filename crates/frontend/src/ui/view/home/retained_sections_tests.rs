use super::*;
use crate::invoke_sender::InvokeSender;
use lianyin_share::structs::{
    invoke::Ivk,
    library::{Library, LibraryMeta},
    music_list::MusicList,
};

fn app() -> App {
    let mut app = super::tests::home_conversion_test_app();
    super::tests::spawn_home_sections(&mut app);
    app
}

// Only the typed backend reply is synthetic. The actual load task, status/
// generation gate, CQ, card builder and retained descendants remain in use.
async fn apply_reply(app: &mut App, mut task: AsyncTask, reply: impl FnOnce(Ivk)) {
    let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
    let run = task.0.take().unwrap();
    let execution = async {
        let result = run(InvokeSender { ivk_tx });
        let responder = async {
            reply(ivk_rx.recv().await.expect("load request"));
        };
        let (result, ()) = tokio::join!(result, responder);
        result
    };
    let mut cq = tokio::time::timeout(std::time::Duration::from_secs(2), execution)
        .await
        .unwrap()
        .unwrap();
    cq.apply(app.world_mut());
    app.world_mut().flush();
}

fn data_cards(world: &World, container: Entity) -> Vec<Entity> {
    world
        .get::<Children>(container)
        .into_iter()
        .flat_map(|children| children.iter())
        .collect()
}

#[tokio::test]
async fn home_library_refresh_retains_cards_and_patches_current_fields() {
    let mut app = app();
    let (container, token, generation) = app
        .world_mut()
        .query_filtered::<(Entity, &HomeCollectionLoad), With<HomeLibraryContainer>>()
        .single(app.world())
        .map(|(entity, state)| (entity, state.token, state.generation))
        .unwrap();
    let action = app
        .world_mut()
        .query_filtered::<Entity, With<HomeAddLibraryAction>>()
        .single(app.world())
        .unwrap();
    let lib = Library {
        meta: LibraryMeta {
            id: "fixture-library".into(),
            name: "Fixture library".into(),
            ..default()
        },
        ..default()
    };
    let i18n = app.world().resource::<crate::i18n::I18n>().clone();
    let response = vec![lib.clone()];
    apply_reply(&mut app, init_home_library_task(i18n, token, generation), |request| {
        let Ivk::GetLibrary(reply, _) = request else {
            panic!("library load")
        };
        assert!(reply.send(Ok(response)).is_ok());
    })
    .await;
    let original = data_cards(app.world(), container)[0];
    let descendants: Vec<_> = app
        .world_mut()
        .query::<&Children>()
        .query(app.world())
        .iter_descendants(original)
        .collect();
    assert!(
        !descendants
            .iter()
            .any(|&node| app.world().get::<HeadlessButton>(node).is_some()),
        "home previews have no nested settings actions"
    );
    app.world_mut().clear_trackers();
    let i18n = app.world().resource::<crate::i18n::I18n>().clone();
    apply_reply(&mut app, init_home_library_task(i18n, token, generation), |request| {
        let Ivk::GetLibrary(reply, _) = request else {
            panic!("library refresh")
        };
        assert!(reply.send(Ok(vec![lib.clone()])).is_ok());
    })
    .await;
    assert_eq!(
        data_cards(app.world(), container),
        vec![original],
        "equal library refresh retains the actual card"
    );
    for child in &descendants {
        if let Some(text) = app.world().entity(*child).get_ref::<Text>() {
            assert!(!text.is_changed());
        }
    }
    let mut updated = lib.clone();
    updated.meta.name = "Updated library".into();
    updated.stats.music_count = 7;
    updated.stats.children_count = 3;
    updated.private.is_scanning = true;
    let i18n = app.world().resource::<crate::i18n::I18n>().clone();
    apply_reply(&mut app, init_home_library_task(i18n, token, generation), |request| {
        let Ivk::GetLibrary(reply, _) = request else {
            panic!("library update")
        };
        assert!(reply.send(Ok(vec![updated])).is_ok());
    })
    .await;
    assert_eq!(data_cards(app.world(), container), vec![original]);
    assert_eq!(
        app.world()
            .get::<crate::ui::widget::lib_item::UiLibraryItem>(original)
            .unwrap()
            .meta
            .name,
        "Updated library"
    );
    let count = crate::ui::view::music::track_count(app.world().resource::<crate::i18n::I18n>(), 7);
    for expected in ["Updated library", &count] {
        assert!(
            descendants.iter().any(|entity| app
                .world()
                .get::<Text>(*entity)
                .is_some_and(|text| text.as_str() == expected)),
            "updated {expected}"
        );
    }
    let i18n = app.world().resource::<crate::i18n::I18n>().clone();
    apply_reply(&mut app, init_home_library_task(i18n, token, generation), |request| {
        let Ivk::GetLibrary(reply, _) = request else {
            panic!("library failure")
        };
        drop(reply);
    })
    .await;
    assert_eq!(
        data_cards(app.world(), container),
        vec![original],
        "refresh failure preserves ready content"
    );
    // A peer can advertise the same library ID. Directory updates must not
    // rebind the local row or open the peer through a local library link.
    use crate::ui::view::library::RemoteLibraryTabData;
    let mut peer = RemoteLibraryTabData::default();
    peer.tabs.push(("peer".into(), "Office".into(), vec![lib]));
    app.insert_resource(peer)
        .add_systems(Update, sections::sync_shared_libraries);
    app.update();
    let rows = data_cards(app.world(), container);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0], original);
    assert_eq!(
        app.world()
            .get::<crate::ui::widget::lib_item::UiLibraryItem>(rows[1])
            .unwrap()
            .endpoint_id
            .as_deref(),
        Some("peer")
    );
    app.world_mut().resource_mut::<RemoteLibraryTabData>().tabs.clear();
    app.update();
    assert_eq!(data_cards(app.world(), container), vec![original]);
    let i18n = app.world().resource::<crate::i18n::I18n>().clone();
    apply_reply(&mut app, init_home_library_task(i18n, token, generation), |request| {
        let Ivk::GetLibrary(reply, _) = request else {
            panic!("empty library reply")
        };
        assert!(reply.send(Ok(Vec::new())).is_ok());
    })
    .await;
    assert!(data_cards(app.world(), container).is_empty());
    assert!(app.world().get_entity(original).is_err());
    assert!(app.world().get_entity(action).is_ok());
}

#[tokio::test]
async fn home_musiclist_refresh_preserves_cards_and_updates_name_count_cover() {
    let mut app = app();
    let (container, token, generation) = app
        .world_mut()
        .query_filtered::<(Entity, &HomeCollectionLoad), With<HomeMusiclistsContainer>>()
        .single(app.world())
        .map(|(entity, state)| (entity, state.token, state.generation))
        .unwrap();
    let import_action = app
        .world_mut()
        .query_filtered::<Entity, With<HomeImportMusiclistAction>>()
        .single(app.world())
        .expect("import action");
    let icons = app.world().resource::<ResSvgIcons>().icons.clone();
    let meta = MusicListDisplayMeta {
        music_list: MusicList {
            id: "fixture-list".into(),
            name: "Fixture list".into(),
            music_count: 2,
            ..default()
        },
        resolved_cover_hash: "old-cover".into(),
    };
    let response = vec![meta.clone()];
    apply_reply(
        &mut app,
        init_home_musiclists_task(icons.clone(), token, generation),
        |request| {
            let Ivk::GetMusiclistsMeta(reply) = request else {
                panic!("musiclist load")
            };
            reply.send(Ok(response)).unwrap();
        },
    )
    .await;
    let card = data_cards(app.world(), container)[0];
    let descendants: Vec<_> = app
        .world_mut()
        .query::<&Children>()
        .query(app.world())
        .iter_descendants(card)
        .collect();
    let cover = descendants
        .iter()
        .copied()
        .find(|entity| {
            app.world()
                .get::<crate::ui::widget::pooled_card_grid::PooledCardCover>(*entity)
                .is_some()
        })
        .unwrap();
    let fallback = app
        .world()
        .get::<Children>(cover)
        .unwrap()
        .iter()
        .find(|entity| {
            app.world()
                .get::<crate::ui::widget::pooled_card_grid::PooledCardCoverFallback>(*entity)
                .is_some()
        })
        .unwrap();
    let image = app.world_mut().resource_mut::<Assets<Image>>().add(Image::default());
    app.world_mut().get_mut::<ImageNode>(cover).unwrap().image = image.clone();
    app.world_mut()
        .get_mut::<crate::ui::widget::pooled_card_grid::PooledCardCover>(cover)
        .unwrap()
        .loaded = true;
    *app.world_mut().get_mut::<Visibility>(fallback).unwrap() = Visibility::Hidden;
    app.world_mut().clear_trackers();
    apply_reply(
        &mut app,
        init_home_musiclists_task(icons.clone(), token, generation),
        |request| {
            let Ivk::GetMusiclistsMeta(reply) = request else {
                panic!("musiclist refresh")
            };
            reply.send(Ok(vec![meta.clone()])).unwrap();
        },
    )
    .await;
    assert_eq!(
        data_cards(app.world(), container),
        vec![card],
        "equal musiclist refresh retains its card"
    );
    for child in &descendants {
        if let Some(text) = app.world().entity(*child).get_ref::<Text>() {
            assert!(!text.is_changed());
        }
    }
    assert_eq!(app.world().get::<ImageNode>(cover).unwrap().image.id(), image.id());
    assert_eq!(*app.world().get::<Visibility>(fallback).unwrap(), Visibility::Hidden);
    let mut updated = meta;
    updated.music_list.name = "Updated list".into();
    updated.music_list.music_count = 9;
    updated.resolved_cover_hash = "new-cover".into();
    apply_reply(
        &mut app,
        init_home_musiclists_task(icons.clone(), token, generation),
        |request| {
            let Ivk::GetMusiclistsMeta(reply) = request else {
                panic!("musiclist update")
            };
            reply.send(Ok(vec![updated.clone()])).unwrap();
        },
    )
    .await;
    assert_eq!(data_cards(app.world(), container), vec![card]);
    let count = crate::ui::view::music::track_count(app.world().resource::<crate::i18n::I18n>(), 9);
    for expected in ["Updated list", &count] {
        assert!(
            descendants.iter().any(|entity| app
                .world()
                .get::<Text>(*entity)
                .is_some_and(|text| text.as_str() == expected)),
            "updated {expected}"
        );
    }
    assert!(descendants.iter().any(|entity| {
        app.world()
            .get::<crate::ui::widget::pooled_card_grid::PooledCardCover>(*entity)
            .is_some_and(|cover| cover.cover_hash == "new-cover" && !cover.loaded)
    }));
    assert_eq!(app.world().get::<ImageNode>(cover).unwrap().image, Handle::default());
    assert_eq!(*app.world().get::<Visibility>(fallback).unwrap(), Visibility::Inherited);
    let second = MusicListDisplayMeta {
        music_list: MusicList {
            id: "second-list".into(),
            name: "Second list".into(),
            ..default()
        },
        ..default()
    };
    apply_reply(
        &mut app,
        init_home_musiclists_task(icons.clone(), token, generation),
        |request| {
            let Ivk::GetMusiclistsMeta(reply) = request else {
                panic!("musiclist membership")
            };
            reply.send(Ok(vec![second.clone(), updated])).unwrap();
        },
    )
    .await;
    let ordered = data_cards(app.world(), container);
    assert_eq!(ordered.len(), 2);
    assert_eq!(ordered[1], card, "existing card moves without being recreated");
    apply_reply(
        &mut app,
        init_home_musiclists_task(icons, token, generation),
        |request| {
            let Ivk::GetMusiclistsMeta(reply) = request else {
                panic!("musiclist deletion")
            };
            reply.send(Ok(vec![second])).unwrap();
        },
    )
    .await;
    assert_eq!(data_cards(app.world(), container), vec![ordered[0]]);
    assert!(app.world().get_entity(card).is_err());
    assert!(app.world().get::<bevy::ui_widgets::Button>(import_action).is_some());
}
