use super::super::*;
use crate::invoke_sender::InvokeSender;
use crate::ui::widget::pooled_card_grid::PooledCardCover;
use bevy::asset::AssetPlugin;
use bevy_resvg::prelude::SvgPlugin;
use lianyin_share::structs::{
    invoke::{FavoritedMusiclistInfo, Ivk},
    music_list::MusicList,
    sharing::{ContentSource, SharedContentMode},
};

fn app(tab: usize) -> (App, Entity) {
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, AssetPlugin::default(), SvgPlugin))
        .init_resource::<Assets<Image>>()
        .insert_resource(crate::i18n::build_i18n("en"))
        .insert_resource(crate::ui::viewport::ViewportSize::Medium)
        .init_resource::<FavoriteMusiclistManualSyncUiState>()
        .insert_resource(MusiclistImportState {
            active_tab: tab,
            local_load_generation: 1,
            favorited_load_generation: 1,
            ..default()
        });
    let icons = crate::plugin::svg_icon::Icons::new(app.world().resource::<AssetServer>().clone());
    app.insert_resource(ResSvgIcons { icons });
    let content = app.world_mut().spawn(musiclist_viewport()).id();
    (app, content)
}
fn meta(id: &str, name: &str) -> MusicListDisplayMeta {
    MusicListDisplayMeta {
        music_list: MusicList {
            id: id.into(),
            name: name.into(),
            music_count: 3,
            ..default()
        },
        resolved_cover_hash: "fixture cover".into(),
    }
}
fn favorite() -> FavoritedMusiclistInfo {
    FavoritedMusiclistInfo {
        meta: meta("favorite", "Original"),
        source: ContentSource {
            origin_endpoint_id: "endpoint".into(),
            auto_update: false,
            origin_id: "origin".into(),
            origin_display_name: "Host".into(),
            mode: SharedContentMode::Favorited,
            resolved_cover_hash_snapshot: None,
            last_synced: None,
            updated_at: chrono::DateTime::UNIX_EPOCH,
            subscription_state: default(),
            content_sync_state: default(),
            availability_state: default(),
            source_state: default(),
            access_state: default(),
            last_seen_revision_id: None,
            last_sync_error: None,
            last_sync_attempt_at: None,
            last_successful_sync_at: None,
            next_auto_sync_after: None,
            last_track_resolution: None,
        },
        sync_meta: default(),
    }
}
// T2: only typed backend replies are synthetic. Real task, generation gate,
// constructors, scroll container and ECS updates are exercised.
async fn apply(app: &mut App, mut task: AsyncTask, reply: impl FnOnce(Ivk)) {
    let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
    let execute = task.0.take().unwrap()(InvokeSender { ivk_tx });
    let respond = async {
        reply(ivk_rx.recv().await.unwrap());
    };
    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        tokio::join!(execute, respond)
    })
    .await
    .unwrap();
    result.unwrap().apply(app.world_mut());
    app.world_mut().flush();
}
fn card(world: &mut World, id: &str) -> Entity {
    world
        .query::<(Entity, &card::MusiclistCardTarget)>()
        .iter(world)
        .find(|(_, key)| key.0 == id)
        .unwrap()
        .0
}
fn viewport(world: &mut World) -> Entity {
    world
        .query_filtered::<Entity, With<bevy_ui_router::prelude::RouteScroll>>()
        .single(world)
        .unwrap()
}
#[tokio::test]
async fn local_musiclist_refresh_retains_scroll_and_card_identity() {
    let (mut app, _) = app(0);
    let value = meta("local", "Original");
    apply(&mut app, loaders::load_local_musiclists_task(1), |request| {
        let Ivk::GetMusiclistsMeta(reply) = request else {
            panic!("local list request")
        };
        reply.send(Ok(vec![value.clone()])).unwrap();
    })
    .await;
    let first = card(app.world_mut(), "local");
    let scroll = viewport(app.world_mut());
    app.world_mut().get_mut::<ScrollPosition>(scroll).unwrap().y = 73.0;
    app.world_mut().clear_trackers();
    apply(&mut app, loaders::load_local_musiclists_task(1), |request| {
        let Ivk::GetMusiclistsMeta(reply) = request else {
            panic!("local list request")
        };
        reply.send(Ok(vec![value])).unwrap();
    })
    .await;
    assert_eq!(card(app.world_mut(), "local"), first, "same list retains card");
    assert_eq!(viewport(app.world_mut()), scroll, "refresh retains scroll viewport");
    assert_eq!(app.world().get::<ScrollPosition>(scroll).unwrap().y, 73.0);
    assert!(
        app.world_mut()
            .query_filtered::<Entity, Changed<Text>>()
            .iter(app.world())
            .next()
            .is_none(),
        "equal refresh must not rewrite text"
    );
    let changed = meta("local", "Renamed");
    let second = meta("second", "Another");
    apply(&mut app, loaders::load_local_musiclists_task(1), |request| {
        let Ivk::GetMusiclistsMeta(reply) = request else {
            panic!("local list request")
        };
        reply.send(Ok(vec![second, changed])).unwrap();
    })
    .await;
    assert_eq!(card(app.world_mut(), "local"), first);
    let owner = app.world().get::<ChildOf>(first).unwrap().parent();
    let button = app
        .world_mut()
        .query::<(Entity, &super::DetailButton)>()
        .iter(app.world())
        .find(|(_, detail)| detail.0 == owner)
        .unwrap()
        .0;
    app.init_resource::<OpenedDetails>().add_observer(capture_detail);
    app.world_mut().trigger(TapActivate { entity: button });
    app.world_mut().flush();
    assert_eq!(
        app.world().resource::<OpenedDetails>().0,
        vec![("local".into(), "Renamed".into(), false)]
    );
    let texts: Vec<_> = app
        .world_mut()
        .query::<&Text>()
        .iter(app.world())
        .map(|text| text.0.clone())
        .collect();
    assert!(texts.contains(&"Renamed".to_string()));
    assert_eq!(app.world().get::<ScrollPosition>(scroll).unwrap().y, 73.0);
    apply(&mut app, loaders::load_local_musiclists_task(1), |request| {
        let Ivk::GetMusiclistsMeta(reply) = request else {
            panic!("local list request")
        };
        reply.send(Ok(vec![])).unwrap();
    })
    .await;
    assert!(app.world().get_entity(first).is_err());
    assert_eq!(viewport(app.world_mut()), scroll);
}
#[tokio::test]
async fn favorited_musiclist_refresh_retains_scroll_and_card_identity() {
    let (mut app, _) = app(1);
    let mut value = favorite();
    value.sync_meta.content_sync_state = lianyin_share::structs::sharing::ContentSyncState::Dirty;
    apply(&mut app, loaders::load_favorited_musiclists_task(1), |request| {
        let Ivk::GetFavoritedMusiclists(reply) = request else {
            panic!("favorite list request")
        };
        reply.send(Ok(vec![value.clone()])).unwrap();
    })
    .await;
    let first = card(app.world_mut(), "favorite");
    let scroll = viewport(app.world_mut());
    let cover = app
        .world_mut()
        .query::<(Entity, &PooledCardCover)>()
        .single(app.world())
        .unwrap()
        .0;
    let image = app.world_mut().resource_mut::<Assets<Image>>().add(Image::default());
    app.world_mut().get_mut::<ImageNode>(cover).unwrap().image = image.clone();
    app.world_mut().get_mut::<PooledCardCover>(cover).unwrap().loaded = true;
    app.world_mut().get_mut::<ScrollPosition>(scroll).unwrap().y = 91.0;
    app.world_mut().clear_trackers();
    apply(&mut app, loaders::load_favorited_musiclists_task(1), |request| {
        let Ivk::GetFavoritedMusiclists(reply) = request else {
            panic!("favorite list request")
        };
        reply.send(Ok(vec![value.clone()])).unwrap();
    })
    .await;
    assert_eq!(card(app.world_mut(), "favorite"), first, "same favorite retains card");
    assert_eq!(viewport(app.world_mut()), scroll);
    assert_eq!(app.world().get::<ScrollPosition>(scroll).unwrap().y, 91.0);
    assert_eq!(app.world().get::<ImageNode>(cover).unwrap().image, image);
    assert!(!app.world().entity(cover).get_ref::<ImageNode>().unwrap().is_changed());
    assert!(
        app.world_mut()
            .query_filtered::<Entity, Changed<Text>>()
            .iter(app.world())
            .next()
            .is_none()
    );
    let button = app
        .world_mut()
        .query_filtered::<Entity, With<super::SyncButton>>()
        .single(app.world())
        .unwrap();
    app.init_resource::<Tasks>().add_observer(capture_task);
    app.world_mut().trigger(TapActivate { entity: button });
    app.world_mut().flush();
    assert!(app.world().get::<bevy::ui::InteractionDisabled>(button).is_some());
    let sync = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
    apply(&mut app, sync, |request| {
        let Ivk::SyncFavoritedMusiclist(reply, args) = request else {
            panic!("manual sync request")
        };
        assert_eq!(args.musiclist_id, "favorite");
        reply
            .send(Ok(lianyin_share::structs::catalog_metadata::CatalogUpdateView {
                operation_id: "operation".into(),
                request_id: "request".into(),
                target: lianyin_share::structs::catalog_metadata::CatalogUpdateTarget::Musiclist("favorite".into()),
                display_name: "Favorite".into(),
                source: lianyin_share::structs::catalog_metadata::CatalogUpdateSource::Peer {
                    endpoint_id: "peer".into(),
                },
                revision: 1,
                phase: lianyin_share::structs::catalog_metadata::CatalogUpdatePhase::Finished,
                counts: Default::default(),
                enumeration_complete: true,
                failure: None,
                differences: vec![],
                failed_scopes: vec![],
            }))
            .unwrap();
    })
    .await;
    assert!(
        app.world()
            .resource::<FavoriteMusiclistManualSyncUiState>()
            .in_flight
            .is_empty()
    );
    let reload = loaders::load_favorited_musiclists_task(1);
    value.meta.music_list.name = "Renamed favorite".into();
    value.meta.music_list.music_count = 7;
    value.meta.resolved_cover_hash = "new fixture cover".into();
    value.source.origin_display_name = "New host".into();
    apply(&mut app, reload, |request| {
        let Ivk::GetFavoritedMusiclists(reply) = request else {
            panic!("favorite reload")
        };
        reply.send(Ok(vec![value.clone()])).unwrap();
    })
    .await;
    assert_eq!(card(app.world_mut(), "favorite"), first);
    assert!(app.world().get::<bevy::ui::InteractionDisabled>(button).is_none());
    assert_eq!(app.world().get::<ImageNode>(cover).unwrap().image, Handle::default());
    assert!(!app.world().get::<PooledCardCover>(cover).unwrap().loaded);
    let owner = app.world().get::<ChildOf>(first).unwrap().parent();
    let detail = app
        .world_mut()
        .query::<(Entity, &super::DetailButton)>()
        .iter(app.world())
        .find(|(_, detail)| detail.0 == owner)
        .unwrap()
        .0;
    app.init_resource::<OpenedDetails>().add_observer(capture_detail);
    app.world_mut().trigger(TapActivate { entity: detail });
    app.world_mut().flush();
    assert_eq!(
        app.world().resource::<OpenedDetails>().0,
        vec![("favorite".into(), "Renamed favorite".into(), true)]
    );
    use bevy::input_focus::{FocusCause, InputFocus};
    app.init_resource::<InputFocus>();
    app.world_mut()
        .resource_mut::<InputFocus>()
        .set(button, FocusCause::Navigated);
    value.sync_meta.source_state = lianyin_share::structs::sharing::FavoriteSourceState::SourceDeleted;
    apply(&mut app, loaders::load_favorited_musiclists_task(1), |request| {
        let Ivk::GetFavoritedMusiclists(reply) = request else {
            panic!("favorite status update")
        };
        reply.send(Ok(vec![value])).unwrap();
    })
    .await;
    assert_eq!(card(app.world_mut(), "favorite"), first);
    assert!(
        app.world().get_entity(button).is_err(),
        "confirmed deleted source loses its refresh action without remounting the card"
    );
    assert_eq!(app.world().resource::<InputFocus>().get(), Some(detail));
    assert!(app.world().get::<super::DetailButton>(detail).is_some());
    assert_eq!(app.world().get::<ScrollPosition>(scroll).unwrap().y, 91.0);
    apply(&mut app, loaders::load_favorited_musiclists_task(1), |request| {
        let Ivk::GetFavoritedMusiclists(reply) = request else {
            panic!("favorite empty reply")
        };
        reply.send(Ok(vec![])).unwrap();
    })
    .await;
    assert!(app.world().get_entity(first).is_err());
    let empty = app
        .world_mut()
        .query_filtered::<Entity, With<crate::ui::catalog_refresh::CatalogEmptyState>>()
        .single(app.world())
        .unwrap();
    app.world_mut().clear_trackers();
    apply(&mut app, loaders::load_favorited_musiclists_task(1), |request| {
        let Ivk::GetFavoritedMusiclists(reply) = request else {
            panic!("favorite repeated empty reply")
        };
        reply.send(Ok(vec![])).unwrap();
    })
    .await;
    assert!(
        app.world().get_entity(empty).is_ok(),
        "equal empty results retain the existing empty state"
    );
    assert!(
        app.world_mut()
            .query_filtered::<Entity, Changed<Text>>()
            .iter(app.world())
            .next()
            .is_none()
    );
}

#[derive(Resource, Default)]
struct Tasks(Vec<AsyncTask>);
fn capture_task(mut event: On<AsyncTask>, mut tasks: ResMut<Tasks>) {
    tasks.0.push(AsyncTask(event.0.take()));
}
#[derive(Resource, Default)]
struct OpenedDetails(Vec<(String, String, bool)>);
fn capture_detail(
    event: On<crate::ui::view::musiclist_detail_dialog::OpenMusiclistDetailDialog>,
    mut opened: ResMut<OpenedDetails>,
) {
    use crate::ui::view::musiclist_detail_dialog::MusiclistDetailDialogTarget;
    match &event.target {
        MusiclistDetailDialogTarget::Local {
            musiclist_id,
            musiclist_name,
        } => opened.0.push((musiclist_id.clone(), musiclist_name.clone(), false)),
        MusiclistDetailDialogTarget::Favorited {
            musiclist_id,
            musiclist_name,
        } => opened.0.push((musiclist_id.clone(), musiclist_name.clone(), true)),
        _ => panic!("local/favorite detail target"),
    }
}

// T2: real production viewport, ordinary cards, normal Bevy/Taffy layout and Scroll observer.
#[test]
fn multirow_musiclist_grid_reports_the_last_row_and_scrolls_to_it() {
    let mut app = crate::router_setup::test_support::normal_ui_layout_app();
    let camera = app
        .world_mut()
        .query_filtered::<Entity, With<Camera2d>>()
        .single(app.world())
        .unwrap();
    let frame = app
        .world_mut()
        .spawn((
            Node {
                width: Val::Px(800.0),
                height: Val::Px(350.0),
                ..default()
            },
            UiTargetCamera(camera),
        ))
        .id();
    let viewport = app.world_mut().spawn((ChildOf(frame), musiclist_viewport())).id();
    let i18n = crate::i18n::build_i18n("en");
    app.insert_resource(i18n.clone());
    let icons = crate::plugin::svg_icon::Icons::new(app.world().resource::<AssetServer>().clone());
    let data = (0..24)
        .map(|index| card::musiclist_card_display_data(&meta(&format!("list-{index}"), "Fixture"), &i18n, None))
        .collect();
    super::update_local_cards(app.world_mut(), viewport, data, icons, false);
    app.finish();
    app.cleanup();
    app.update();
    app.update();
    let grid = app.world().get::<Children>(viewport).unwrap()[0];
    let last = *app.world().get::<Children>(grid).unwrap().last().unwrap();
    let geometry = |world: &World, entity| {
        let size = world.get::<ComputedNode>(entity).unwrap().size();
        let center = world.get::<UiGlobalTransform>(entity).unwrap().affine().translation;
        (center.y - size.y * 0.5, center.y + size.y * 0.5)
    };
    let (top, bottom) = geometry(app.world(), viewport);
    let (_, last_bottom) = geometry(app.world(), last);
    let content = app.world().get::<ComputedNode>(viewport).unwrap().content_size().y;
    assert!(
        last_bottom > bottom + 350.0,
        "fixture has several rows beyond the viewport"
    );
    assert!(
        content >= last_bottom - top - 1.0,
        "reported content extent must include the final row: content={content}, bottom={last_bottom}, top={top}"
    );
    app.world_mut().trigger(ui_widget::Scroll {
        entity: viewport,
        delta: Vec2::new(0.0, 100_000.0),
        original_delta: Vec2::new(0.0, 100_000.0),
        unit: bevy::input::mouse::MouseScrollUnit::Pixel,
        source: ui_widget::ScrollSource::Wheel,
    });
    app.update();
    let (_, last_bottom) = geometry(app.world(), last);
    assert!(app.world().get::<ScrollPosition>(viewport).unwrap().y > 350.0);
    assert!(
        last_bottom <= bottom + 1.0 && last_bottom > top,
        "last row must be reachable within the viewport"
    );
}
