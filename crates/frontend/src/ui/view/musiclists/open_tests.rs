//! T2: real card observer, router and detail builder; only backend Invoke replies are substituted.
use super::super::MusiclistsPageRoot;
use super::*;
use crate::{
    i18n::build_i18n,
    invoke_sender::InvokeSender,
    plugin::svg_icon::Icons,
    router_setup::{TestNavigationPlugin, test_support::settle_navigation},
    ui::view::{musiclist, musiclists::MusiclistsPlugin},
    ui::widget::pooled_music_list::MusicListDataSource,
};
use bevy::{asset::AssetApp, ecs::world::CommandQueue};
use lianyin_share::structs::{
    invoke::{GetMusiclistReturn, Ivk, MaterializeRemoteMusiclistSnapshotReturn},
    music_list::{ListKind, MusicList, SourceType},
};

#[derive(Resource, Default)]
struct Tasks(Vec<AsyncTask>);

fn open_remote() -> (App, Entity) {
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, TestNavigationPlugin))
        .init_asset::<bevy_resvg::prelude::SvgAsset>()
        .insert_resource(build_i18n("en"))
        .add_plugins((MusiclistsPlugin, musiclist::MusiclistViewPlugin))
        .init_resource::<Tasks>()
        .add_observer(|mut event: On<AsyncTask>, mut tasks: ResMut<Tasks>| {
            tasks.0.push(AsyncTask(event.0.take()));
        });
    let icons = Icons::new(app.world().resource::<AssetServer>().clone());
    app.insert_resource(ResSvgIcons { icons });
    register_page_fixture(&mut app, R_MUSICLIST_DETAIL, musiclist::build);
    register_page_fixture(&mut app, R_MUSICLISTS, |world, parent, _| {
        let root = world.spawn((ChildOf(parent), MusiclistsPageRoot)).id();
        world.spawn((
            ChildOf(root),
            RemoteMusiclistCardTarget {
                endpoint_id: "endpoint-a".into(),
                musiclist_id: "remote-list".into(),
            },
        ));
        root
    });
    push_page_fixture(app.world_mut(), R_MUSICLISTS, PageArgs::new());
    settle_navigation(&mut app);
    let card = app
        .world_mut()
        .query_filtered::<Entity, With<RemoteMusiclistCardTarget>>()
        .single(app.world())
        .unwrap();
    app.world_mut().trigger(TapActivate { entity: card });
    settle_navigation(&mut app);
    let current = app.world().resource::<PageNavigationState>().current().unwrap();
    assert_eq!(
        current.route_id, R_MUSICLIST_DETAIL,
        "click must navigate before any backend reply"
    );
    let owner = current.instance().unwrap();
    assert!(has_text(&mut app, "Loading..."));
    assert_eq!(app.world().resource::<Tasks>().0.len(), 1);
    (app, owner)
}

fn has_text(app: &mut App, value: &str) -> bool {
    app.world_mut()
        .query::<&Text>()
        .iter(app.world())
        .any(|text| text.0 == value)
}

fn click_text(app: &mut App, label: &str) {
    let text = app
        .world_mut()
        .query::<(Entity, &Text)>()
        .iter(app.world())
        .find(|(_, text)| text.0 == label)
        .unwrap()
        .0;
    let button = app.world().get::<ChildOf>(text).unwrap().parent();
    app.world_mut().trigger(TapActivate { entity: button });
    app.update();
}

fn run_task(
    app: &mut App,
) -> (
    tokio::task::JoinHandle<anyhow::Result<CommandQueue>>,
    tokio::sync::mpsc::Receiver<Ivk>,
) {
    let run = app.world_mut().resource_mut::<Tasks>().0.remove(0).0.unwrap();
    let (ivk_tx, ivk_rx) = tokio::sync::mpsc::channel(2);
    (tokio::spawn(run(InvokeSender { ivk_tx })), ivk_rx)
}

async fn reply_materialize(rx: &mut tokio::sync::mpsc::Receiver<Ivk>) {
    let Some(Ivk::MaterializeRemoteMusiclistSnapshot(reply, params)) = rx.recv().await else {
        panic!("expected remote materialization");
    };
    assert_eq!(
        (params.endpoint_id.as_str(), params.musiclist_id.as_str()),
        ("endpoint-a", "remote-list")
    );
    reply
        .send(Ok(MaterializeRemoteMusiclistSnapshotReturn {
            local_musiclist_id: "snapshot-a".into(),
        }))
        .unwrap();
}

async fn reply_snapshot(rx: &mut tokio::sync::mpsc::Receiver<Ivk>) {
    let Some(Ivk::GetMusiclist(reply, params)) = rx.recv().await else {
        panic!("expected local snapshot read")
    };
    assert_eq!(params.id, "snapshot-a");
    reply
        .send(Ok(GetMusiclistReturn {
            music_list: MusicList {
                id: "snapshot-a".into(),
                name: "Remote Mix".into(),
                kind: ListKind::Collection,
                source_type: SourceType::RemoteMusiclistSnapshot,
                source_filter: Some(serde_json::json!({
                    "endpoint_id": "endpoint-a", "musiclist_id": "remote-list", "origin_display_name": "Remote",
                })),
                ..default()
            },
            music_ids: vec![],
            resolved_cover_hash: String::new(),
            can_delete: false,
            can_rename: false,
        }))
        .unwrap();
}

async fn materialize(app: &mut App) -> Entity {
    let depth = app.world().resource::<PageNavigationState>().depth();
    let (task, mut rx) = run_task(app);
    reply_materialize(&mut rx).await;
    task.await.unwrap().unwrap().apply(app.world_mut());
    settle_navigation(app);
    let nav = app.world().resource::<PageNavigationState>();
    assert_eq!(nav.depth(), depth, "resolution must not add a history step");
    let page = nav.current().unwrap();
    assert_eq!(page.params.raw("id"), Some("snapshot-a"));
    assert_eq!(page.params.raw("endpoint_id"), None);
    page.instance().unwrap()
}

#[tokio::test]
async fn remote_musiclist_open_immediately_shows_loading_then_failure_retry_and_content() {
    let (mut app, _) = open_remote();
    let owner = materialize(&mut app).await;
    let (task, mut rx) = run_task(&mut app);
    reply_snapshot(&mut rx).await;
    let Some(Ivk::GetMusiclistEntries(reply, _)) = rx.recv().await else {
        panic!("expected entries")
    };
    assert!(has_text(&mut app, "Loading..."), "metadata alone must not end loading");
    reply.send(Err(anyhow::anyhow!("synthetic entries failure"))).unwrap();
    task.await.unwrap().unwrap().apply(app.world_mut());
    assert!(!has_text(&mut app, "Loading..."));
    assert!(has_text(&mut app, "Retry"));
    click_text(&mut app, "Retry");
    assert!(has_text(&mut app, "Loading..."));
    let (task, mut rx) = run_task(&mut app);
    reply_snapshot(&mut rx).await;
    let Some(Ivk::GetMusiclistEntries(reply, _)) = rx.recv().await else {
        panic!("expected entries")
    };
    reply.send(Ok(Default::default())).unwrap();
    task.await.unwrap().unwrap().apply(app.world_mut());
    app.update();
    assert!(has_text(&mut app, "Remote Mix"));
    assert!(!has_text(&mut app, "Loading..."));
    assert!(!has_text(&mut app, "Retry"));
    assert!(app.world().get::<MusicListDataSource>(owner).is_some());
    assert_eq!(
        app.world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .instance(),
        Some(owner)
    );
}

#[tokio::test]
async fn remote_musiclist_open_completion_after_back_does_not_navigate_or_restore_detail() {
    let (mut app, owner) = open_remote();
    let (task, mut rx) = run_task(&mut app);
    // Hold the first reply while the user leaves. Submitted backend work still settles.
    click_text(&mut app, "Back");
    settle_navigation(&mut app);
    assert_eq!(
        app.world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .route_id,
        R_MUSICLISTS
    );
    reply_materialize(&mut rx).await;
    task.await.unwrap().unwrap().apply(app.world_mut());
    settle_navigation(&mut app);
    assert_eq!(
        app.world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .route_id,
        R_MUSICLISTS
    );
    assert!(app.world().get_entity(owner).is_err());
    assert!(!has_text(&mut app, "Remote Mix"));
}

#[tokio::test]
async fn shared_catalog_exact_read_remote_detail_stops_after_source_loss_or_detail_revocation() {
    use lianyin_share::structs::{invoke::RemoteBrowseAvailability, permission::Permissions};

    for offline in [true, false] {
        let (mut app, _) = open_remote();
        let (task, mut rx) = run_task(&mut app);
        let mut snapshot = crate::ui::ui_event::browse_snapshot(&["endpoint-a"]);
        let client = &mut snapshot.clients_mut()[0];
        client.browse_availability = if offline {
            RemoteBrowseAvailability::Offline
        } else {
            RemoteBrowseAvailability::Ready { publication: 1 }
        };
        client.relationship_view.facts.effective_remote_permissions = Some(if offline {
            Permissions::LIB_READ_META | Permissions::LIB_READ_DETAIL
        } else {
            Permissions::LIB_READ_META
        });
        app.world_mut().trigger(snapshot);
        app.update();
        assert!(!has_text(&mut app, "Loading..."));
        assert!(has_text(&mut app, "Retry"));
        reply_materialize(&mut rx).await;
        task.await.unwrap().unwrap().apply(app.world_mut());
        assert!(!has_text(&mut app, "Remote Mix"));
        assert!(has_text(&mut app, "Retry"));
    }
}

/// T2: snapshot read -> real page source -> row/toolbar playback -> refresh -> Back.
/// Backend replies and row pool binding are controlled; navigation and click consumers are real.
#[tokio::test]
async fn remote_musiclist_snapshot_drives_playback_refresh_and_history_reuse() {
    use crate::ui::widget::music_item_menu::MusiclistRefreshRequested;
    use crate::ui::widget::pooled_music_list::{PooledMusicData, on_music_item_click};
    use lianyin_share::structs::{
        invoke::PlaySourceContext,
        invoke::{GetMusiclistEntriesReturn, PlaylistTrackEntry},
        music::MusicMeta,
        player_state::{ZoneControlAuthoritySnapshot, ZoneControlAuthorityState},
    };
    let (mut app, _) = open_remote();
    app.init_resource::<ResLibraryDetailContext>()
        .add_observer(on_music_item_click);
    let mut cache = crate::ui::player_state_cache::PlayerStateCache::default();
    cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision: 1,
        authority: ZoneControlAuthorityState::Active {
            target: crate::zone_test_support::target("zone-a"),
        },
        summaries: vec![],
    });
    app.insert_resource(cache);
    let owner = materialize(&mut app).await;
    let items: Vec<_> = (1..=40)
        .map(|index| {
            let id: lianyin_share::structs::music::MusicId = uuid::Uuid::from_u128(index).into();
            PlaylistTrackEntry {
                live_source: None,
                entry_id: uuid::Uuid::from_u128(index + 100).into(),
                sort_order: index as i64,
                music_id: id.clone(),
                music: MusicMeta {
                    id,
                    title: format!("Track {index}"),
                    ..default()
                },
            }
        })
        .collect();
    async fn finish(app: &mut App, items: Vec<PlaylistTrackEntry>) {
        let (task, mut rx) = run_task(app);
        reply_snapshot(&mut rx).await;
        let Some(Ivk::GetMusiclistEntries(reply, params)) = rx.recv().await else {
            panic!("entries")
        };
        assert_eq!(params.musiclist_id, "snapshot-a");
        reply
            .send(Ok(GetMusiclistEntriesReturn {
                total: items.len() as u64,
                items,
                has_more: false,
            }))
            .unwrap();
        task.await.unwrap().unwrap().apply(app.world_mut());
        app.update();
    }
    finish(&mut app, items.clone()).await;
    let row_data = app.world().get::<MusicListDataSource>(owner).unwrap().items[1].clone();
    let row = app.world_mut().spawn((ChildOf(owner), PooledMusicData(row_data))).id();
    app.world_mut().trigger(TapActivate { entity: row });
    app.world_mut().flush();
    let (task, mut rx) = run_task(&mut app);
    let Some(Ivk::Sequenced { request, .. }) = rx.recv().await else {
        panic!("sequenced playback")
    };
    let Ivk::LianYin(reply, params) = *request else {
        panic!("single-track playback")
    };
    assert_eq!(params.music_id, uuid::Uuid::from_u128(2).into());
    assert!(
        matches!(params.source_context, PlaySourceContext::Musiclist { musiclist_id, entry_id } if musiclist_id == "snapshot-a" && entry_id == Some(items[1].entry_id.clone()))
    );
    reply.send(Err(anyhow::anyhow!("no audio in fixture"))).unwrap();
    let _ = task.await.unwrap().unwrap();
    let play_all = app
        .world_mut()
        .query::<(Entity, &Name)>()
        .iter(app.world())
        .find(|(_, name)| name.as_str() == "musiclist_play_all_btn")
        .unwrap()
        .0;
    app.world_mut().trigger(TapActivate { entity: play_all });
    app.world_mut().flush();
    let (task, mut rx) = run_task(&mut app);
    let Some(Ivk::Sequenced { request, .. }) = rx.recv().await else {
        panic!("sequenced playback")
    };
    let Ivk::LianYinlist(reply, params) = *request else {
        panic!("play all")
    };
    assert_eq!(params.musiclist_id, "snapshot-a");
    reply.send(Err(anyhow::anyhow!("no audio in fixture"))).unwrap();
    let _ = task.await.unwrap().unwrap();
    let list = app
        .world_mut()
        .query::<(Entity, &Name)>()
        .iter(app.world())
        .find(|(_, name)| name.as_str() == "musiclist_list")
        .unwrap()
        .0;
    app.world_mut()
        .entity_mut(list)
        .insert(ScrollPosition(Vec2::new(0.0, 640.0)));
    app.world_mut().trigger(MusiclistRefreshRequested {
        musiclist_id: "snapshot-a".into(),
    });
    app.world_mut().flush();
    finish(&mut app, items[..39].to_vec()).await;
    assert_eq!(app.world().get::<ScrollPosition>(list).unwrap().0.y, 640.0);
    let tracks = app
        .world()
        .get::<Children>(list)
        .unwrap()
        .iter()
        .find_map(|child| app.world().get::<ui_widget::PooledList>(child))
        .expect("the same viewport retains its virtual track list");
    assert_eq!(tracks.total_count, 39);
    assert_eq!(app.world().get::<MusicListDataSource>(owner).unwrap().len(), 39);
    push_page_fixture(app.world_mut(), R_MUSICLISTS, PageArgs::new());
    settle_navigation(&mut app);
    with_page_navigation(app.world_mut(), |nav| nav.back());
    settle_navigation(&mut app);
    // The first request on Back is GetMusiclist, not remote materialization.
    finish(&mut app, items).await;
    assert!(has_text(&mut app, "Remote Mix"));
}
