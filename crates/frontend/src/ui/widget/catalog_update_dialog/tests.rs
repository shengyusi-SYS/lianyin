use super::*;
use crate::plugin::svg_icon::Icons;
use lianyin_share::structs::catalog_metadata::{CatalogGroupDifference, CatalogUpdateCounts, CatalogUpdateFailedScope};

#[derive(Resource, Default)]
pub(super) struct Tasks(pub(super) Vec<AsyncTask>);

pub(super) fn app() -> App {
    // T2: actual UI observers and ECS ownership; no backend/platform runtime.
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, AssetPlugin::default(), CatalogUpdateDialogPlugin))
        .init_asset::<bevy_resvg::prelude::SvgAsset>()
        .insert_resource(crate::i18n::build_i18n("en"))
        .init_resource::<Tasks>()
        .add_observer(|mut event: On<AsyncTask>, mut tasks: ResMut<Tasks>| tasks.0.push(AsyncTask(event.0.take())));
    let icons = Icons::new(app.world().resource::<AssetServer>().clone());
    app.insert_resource(ResSvgIcons { icons });
    app.world_mut().spawn(PopupLayer);
    app
}

pub(super) fn view(id: &str, revision: u64, phase: CatalogUpdatePhase) -> CatalogUpdateView {
    CatalogUpdateView {
        operation_id: id.into(),
        request_id: format!("request-{id}"),
        target: CatalogUpdateTarget::Library(id.into()),
        display_name: format!("Scope {id}"),
        source: lianyin_share::structs::catalog_metadata::CatalogUpdateSource::Peer {
            endpoint_id: "peer".into(),
        },
        revision,
        phase,
        counts: CatalogUpdateCounts::default(),
        enumeration_complete: false,
        failure: None,
        differences: Vec::new(),
        failed_scopes: Vec::new(),
    }
}

#[test]
fn catalog_update_ui_collects_without_popup_and_keeps_other_targets_independent() {
    let mut app = app();
    let layer = app
        .world_mut()
        .query_filtered::<Entity, With<PopupLayer>>()
        .single(app.world())
        .unwrap();
    app.world_mut().entity_mut(layer).despawn();
    for update in [
        view("a", 1, CatalogUpdatePhase::Fetching),
        view("a", 3, CatalogUpdatePhase::Reviewing),
        view("a", 2, CatalogUpdatePhase::Fetching),
        view("b", 1, CatalogUpdatePhase::Reviewing),
        view("finished", 1, CatalogUpdatePhase::Finished),
    ] {
        app.world_mut().trigger(CatalogUpdateChanged(update));
    }
    app.world_mut().flush();
    let ui = app.world().resource::<CatalogUpdateUi>();
    assert_eq!(ui.operations.len(), 3);
    assert_eq!(ui.operations[0].revision, 3);
    assert!(ui.session.is_none());
    assert_eq!(
        app.world().resource::<Tasks>().0.len(),
        0,
        "receiving a review must not require a consumer handshake"
    );

    // A new target operation may reach the consumer before the earlier Start reply.
    let mut current = view("019a2000-0001-7000-8000-000000000000", 3, CatalogUpdatePhase::Reviewing);
    current.target = CatalogUpdateTarget::Library("late-start".into());
    let mut older = view("019a2000-0000-7000-8000-000000000000", 1, CatalogUpdatePhase::Fetching);
    older.target = current.target.clone();
    app.world_mut().trigger(CatalogUpdateChanged(current.clone()));
    app.world_mut().trigger(PresentCatalogUpdate(older));
    let ui = app.world().resource::<CatalogUpdateUi>();
    assert_eq!(
        ui.operations.iter().find(|view| view.target == current.target),
        Some(&current)
    );
    assert!(!ui.closed.contains(&current.operation_id));
    let mut next = view("019a2000-0002-7000-8000-000000000000", 1, CatalogUpdatePhase::Fetching);
    next.target = current.target.clone();
    app.world_mut().trigger(PresentCatalogUpdate(next));
    assert!(app.world().resource::<Tasks>().0.is_empty());
}

pub(super) fn show(app: &mut App, target: CatalogUpdateTarget) {
    let opener = app.world_mut().spawn_empty().id();
    app.world_mut().trigger(ShowCatalogUpdate(target, opener));
    app.world_mut().flush();
}

#[tokio::test]
async fn catalog_update_ui_choice_uses_operation_revision_and_installs_the_new_view() {
    let mut app = app();
    let mut reviewing = view("a", 7, CatalogUpdatePhase::Reviewing);
    let remote = lianyin_share::structs::music::MusicId::new();
    reviewing.differences.push(CatalogMetadataDifference {
        music_id: lianyin_share::structs::music::MusicId::new(),
        remote_music_id: remote,
        current: CatalogMetadata::default(),
        incoming: CatalogMetadata::default(),
        known_empty_groups: Vec::new(),
        groups: vec![CatalogGroupDifference {
            group: MetadataGroup::Title,
            protected: false,
        }],
    });
    app.world_mut().trigger(PresentCatalogUpdate(reviewing.clone()));
    show(&mut app, reviewing.target.clone());
    app.world_mut().flush();
    assert!(app.world().resource::<Tasks>().0.is_empty());
    let session = app.world().resource::<CatalogUpdateUi>().session.clone().unwrap();
    let action = CatalogDialogAction {
        session,
        operation_id: "a".into(),
        revision: 7,
        action: ReviewAction::Decide(CatalogUpdateDecision::KeepRemaining),
    };
    app.world_mut().trigger(CatalogDialogAction {
        revision: 6,
        ..action.clone()
    });
    app.world_mut().flush();
    assert!(
        app.world().resource::<Tasks>().0.is_empty(),
        "stale visible actions do not send a choice"
    );
    app.world_mut().trigger(action);
    app.world_mut().flush();
    let mut task = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
    let run = task.0.take().unwrap();
    let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
    let mut next = reviewing;
    next.revision = 8;
    next.phase = CatalogUpdatePhase::Fetching;
    next.differences.clear();
    next.counts.kept_groups = 1;
    let response = next.clone();
    let responder = tokio::spawn(async move {
        let Some(lianyin_share::structs::invoke::Ivk::DecideCatalogUpdate(reply, request)) = ivk_rx.recv().await else {
            panic!("actual generated decide invoke expected")
        };
        assert_eq!(request.operation_id, "a");
        assert_eq!(request.view_revision, 7);
        assert_eq!(request.decision, CatalogUpdateDecision::KeepRemaining);
        reply.send(Ok(response)).unwrap();
    });
    let mut cq = run(crate::invoke_sender::InvokeSender { ivk_tx }).await.unwrap();
    responder.await.unwrap();
    cq.apply(app.world_mut());
    let ui = app.world().resource::<CatalogUpdateUi>();
    assert_eq!(ui.operations[0], next);
    assert!(ui.busy.is_empty());
}

// T2: PresentCatalogUpdate -> UI state -> real render_panel Text components.
// A formatter-only test would miss wiring the structured comparison into the
// existing review.
#[test]
fn catalog_update_ui_renders_structured_changes_with_identical_flat_summaries() {
    use lianyin_share::structs::music::{ArtistCreditMember, CatalogIdentifier, CatalogIdentifierKind};
    let mut app = app();
    let mut current = CatalogMetadata::default();
    current.meta.artist = "River & Moon".into();
    current.meta.artists = vec!["River".into(), "Moon".into()];
    current.meta.album = "Night".into();
    current.meta.album_artist = "River & Moon".into();
    current.meta.artist_credit.display = "River & Moon".into();
    current.meta.artist_credit.members = vec![
        ArtistCreditMember {
            name: "River".into(),
            join_phrase: " & ".into(),
            sort_name: "River, The".into(),
            ..Default::default()
        },
        ArtistCreditMember {
            name: "Moon".into(),
            ..Default::default()
        },
    ];
    current
        .meta
        .artist_credit
        .unassigned_identifiers
        .push(CatalogIdentifier {
            kind: CatalogIdentifierKind::Artist,
            authority: "musicbrainz".into(),
            value: "unassigned-artist".into(),
        });
    let shared_id = CatalogIdentifier {
        kind: CatalogIdentifierKind::ReleaseGroup,
        authority: "musicbrainz".into(),
        value: "unchanged-group-evidence".into(),
    };
    current.meta.release.identifiers = vec![
        shared_id,
        CatalogIdentifier {
            kind: CatalogIdentifierKind::Release,
            authority: "musicbrainz".into(),
            value: "original-release".into(),
        },
    ];
    current.meta.release.version = "Original".into();
    current.meta.release.release_date = "2001".into();
    current.meta.release.credit = current.meta.artist_credit.clone();
    let mut incoming = current.clone();
    incoming.meta.artist_credit.unassigned_identifiers.clear();
    incoming.meta.artist_credit.members.swap(0, 1);
    incoming.meta.artist_credit.members[0].join_phrase = " feat. ".into();
    incoming.meta.artist_credit.members[1].join_phrase.clear();
    incoming.meta.release.credit = incoming.meta.artist_credit.clone();
    incoming.meta.release.version = "Deluxe".into();
    incoming.meta.release.release_date = "2026-10".into();
    incoming.meta.release.original_date = "2001".into();
    incoming.meta.release.track_total = Some(14);
    incoming.meta.release.disc_total = Some(2);
    incoming.meta.release.identifiers[1].value = "deluxe-release".into();
    let mut reviewing = view("structured", 1, CatalogUpdatePhase::Reviewing);
    reviewing.differences.push(CatalogMetadataDifference {
        music_id: lianyin_share::structs::music::MusicId::new(),
        remote_music_id: lianyin_share::structs::music::MusicId::new(),
        current,
        incoming,
        known_empty_groups: Vec::new(),
        groups: vec![
            CatalogGroupDifference {
                group: MetadataGroup::Artist,
                protected: false,
            },
            CatalogGroupDifference {
                group: MetadataGroup::Release,
                protected: false,
            },
        ],
    });
    let target = reviewing.target.clone();
    app.world_mut().trigger(PresentCatalogUpdate(reviewing));
    show(&mut app, target);
    app.world_mut().resource_mut::<CatalogUpdateUi>().track_index = 0;
    app.update();
    let rendered = app
        .world_mut()
        .query::<&Text>()
        .iter(app.world())
        .map(|text| text.0.clone())
        .collect::<Vec<_>>();
    let current_artist = rendered
        .iter()
        .find(|text| text.contains("1. River"))
        .expect("current ordered credit is rendered");
    assert!(current_artist.contains("2. Moon"));
    assert!(current_artist.contains("Changed unassigned identifiers: Artist ID (musicbrainz): unassigned-artist"));
    assert!(current_artist.contains("Sort name: \"River, The\""));
    let incoming_artist = rendered
        .iter()
        .find(|text| text.contains("1. Moon"))
        .expect("incoming ordered credit is rendered");
    assert!(incoming_artist.contains("2. River"));
    assert!(incoming_artist.contains("Changed unassigned identifiers: No additional identifiers on this side"));
    assert!(incoming_artist.contains("Join phrase: \" feat. \""));
    let current_release = rendered
        .iter()
        .find(|text| text.contains("Edition: Original"))
        .expect("current edition is rendered");
    assert!(current_release.contains("Release date: 2001"));
    assert!(current_release.contains("Release ID (musicbrainz): original-release"));
    let incoming_release = rendered
        .iter()
        .find(|text| text.contains("Edition: Deluxe"))
        .expect("incoming edition is rendered");
    for evidence in [
        "Release date: 2026-10",
        "Original release date: 2001",
        "Total tracks: 14",
        "Total discs: 2",
        "Release ID (musicbrainz): deluxe-release",
    ] {
        assert!(
            incoming_release.contains(evidence),
            "missing rendered evidence: {evidence}"
        );
    }
    assert!(rendered.iter().all(|text| !text.contains("unchanged-group-evidence")));
}

#[test]
fn catalog_update_ui_keeps_legacy_credit_readable_when_structured_credit_is_absent() {
    let mut app = app();
    let mut current = CatalogMetadata::default();
    current.meta.artist = "AC/DC".into();
    current.meta.album = "Legacy album".into();
    let mut incoming = current.clone();
    incoming.meta.artist = "Updated credit".into();
    incoming.meta.album = "Updated album".into();
    let mut reviewing = view("legacy", 1, CatalogUpdatePhase::Reviewing);
    reviewing.differences.push(CatalogMetadataDifference {
        music_id: lianyin_share::structs::music::MusicId::new(),
        remote_music_id: lianyin_share::structs::music::MusicId::new(),
        current,
        incoming,
        known_empty_groups: Vec::new(),
        groups: vec![
            CatalogGroupDifference {
                group: MetadataGroup::Artist,
                protected: false,
            },
            CatalogGroupDifference {
                group: MetadataGroup::Release,
                protected: false,
            },
        ],
    });
    let target = reviewing.target.clone();
    app.world_mut().trigger(PresentCatalogUpdate(reviewing));
    show(&mut app, target);
    app.world_mut().resource_mut::<CatalogUpdateUi>().track_index = 0;
    app.update();
    let rendered = app
        .world_mut()
        .query::<&Text>()
        .iter(app.world())
        .map(|text| text.0.clone())
        .collect::<Vec<_>>();
    for expected in [
        "Artist: AC/DC",
        "Artist: Updated credit",
        "Album: Legacy album",
        "Album: Updated album",
    ] {
        assert!(
            rendered.iter().any(|text| text == expected),
            "missing legacy value: {expected}"
        );
    }
}

// T2: actual presenter, dialog lifecycle and out-of-order projections. A scan has no
// modal owner; resolving differences returns it to the background without cancel.
#[test]
fn catalog_update_external_scan_stays_background_and_ignores_older_projection() {
    use lianyin_share::structs::catalog_metadata::CatalogUpdateSource;
    let mut app = app();
    app.add_plugins(ui_widget::DialogPlugin);
    let mut scan = view("external", 1, CatalogUpdatePhase::Fetching);
    scan.source = CatalogUpdateSource::External {
        library_id: "external".into(),
    };
    app.world_mut().trigger(PresentCatalogUpdate(scan.clone()));
    app.world_mut().flush();
    assert_eq!(app.world().resource::<CatalogUpdateUi>().operations.len(), 1);
    assert_eq!(
        app.world_mut()
            .query::<&ui_widget::DialogOverlay>()
            .iter(app.world())
            .count(),
        0
    );
    let unrelated = app.world_mut().spawn(ui_widget::dialog_overlay_bundle()).id();
    app.world_mut()
        .trigger(ui_widget::RequestDialogClose { entity: unrelated });
    app.world_mut().flush();
    assert!(
        app.world().resource::<Tasks>().0.is_empty(),
        "closing a page/dialog cannot cancel an unowned scan"
    );

    let difference = CatalogMetadataDifference {
        music_id: lianyin_share::structs::music::MusicId::new(),
        remote_music_id: lianyin_share::structs::music::MusicId::new(),
        current: CatalogMetadata::default(),
        incoming: CatalogMetadata::default(),
        known_empty_groups: vec![],
        groups: vec![CatalogGroupDifference {
            group: MetadataGroup::Title,
            protected: false,
        }],
    };
    scan.differences.push(difference.clone());
    scan.revision = 2;
    scan.phase = CatalogUpdatePhase::Reviewing;
    app.world_mut().trigger(CatalogUpdateChanged(scan.clone()));
    app.world_mut().flush();
    assert_eq!(app.world().resource::<CatalogUpdateUi>().operations.len(), 1);
    assert!(app.world().resource::<Tasks>().0.is_empty());
    let old = scan.clone();

    scan.revision = 3;
    scan.phase = CatalogUpdatePhase::Fetching;
    scan.differences.clear();
    app.world_mut().trigger(CatalogUpdateChanged(scan.clone()));
    app.world_mut().flush();
    assert_eq!(app.world().resource::<CatalogUpdateUi>().operations.len(), 1);
    assert_eq!(
        app.world_mut()
            .query::<&ui_widget::DialogOverlay>()
            .iter(app.world())
            .count(),
        0
    );
    app.world_mut().trigger(PresentCatalogUpdate(old));
    app.world_mut().flush();
    assert!(
        app.world().resource::<Tasks>().0.is_empty(),
        "late projections must not cancel the detached worker"
    );
    assert_eq!(app.world().resource::<CatalogUpdateUi>().operations.len(), 1);

    scan.revision = 4;
    scan.phase = CatalogUpdatePhase::Reviewing;
    scan.differences.push(difference);
    app.world_mut().trigger(CatalogUpdateChanged(scan.clone()));
    app.world_mut().flush();
    assert_eq!(
        app.world().resource::<CatalogUpdateUi>().operations.len(),
        1,
        "a later page can still request a choice"
    );
    let mut stale = scan.clone();
    stale.revision = 3;
    stale.phase = CatalogUpdatePhase::Fetching;
    app.world_mut().trigger(CatalogUpdateChanged(stale));
    assert_eq!(app.world().resource::<CatalogUpdateUi>().operations[0].revision, 4);
    assert!(app.world().resource::<Tasks>().0.is_empty());
    scan.revision = 5;
    scan.phase = CatalogUpdatePhase::Finished;
    scan.differences.clear();
    app.world_mut().trigger(CatalogUpdateChanged(scan));
    app.world_mut().flush();
    assert!(app.world().resource::<Tasks>().0.is_empty());
    assert!(app.world().resource::<CatalogUpdateUi>().session.is_none());
}

// T2: generated Get/Decide/Cancel Invokes, real CQ projection and dialog
// removal; only backend I/O is replaced. Reopening never sends Start.
#[tokio::test]
async fn catalog_update_target_reopens_same_operation_decides_after_hide_and_stops_only_selected() {
    use lianyin_share::structs::invoke::Ivk;
    let mut app = app();
    let first = view("a", 2, CatalogUpdatePhase::Reviewing);
    let other = view("b", 1, CatalogUpdatePhase::Fetching);
    app.world_mut().trigger(CatalogUpdateChanged(first.clone()));
    app.world_mut().trigger(CatalogUpdateChanged(other.clone()));
    app.world_mut().flush();
    assert!(app.world().resource::<Tasks>().0.is_empty());
    let opener = app.world_mut().spawn_empty().id();
    for _ in 0..2 {
        app.world_mut().trigger(OpenCatalogUpdate {
            target: first.target.clone(),
            opener,
        });
        app.world_mut().flush();
        let mut task = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
        let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
        let run = task.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx });
        let respond = async {
            let Ivk::GetCatalogUpdate(reply, request) = rx.recv().await.unwrap() else {
                panic!("reopen must only read");
            };
            assert_eq!(request.target, first.target);
            reply.send(Ok(Some(first.clone()))).unwrap();
        };
        let (result, ()) = tokio::join!(run, respond);
        result.unwrap().apply(app.world_mut());
        app.world_mut().flush();
        assert_eq!(
            app.world()
                .resource::<CatalogUpdateUi>()
                .current()
                .unwrap()
                .operation_id,
            "a"
        );
        let root = app
            .world_mut()
            .query_filtered::<Entity, With<CatalogUpdateDialogState>>()
            .single(app.world())
            .unwrap();
        app.world_mut().entity_mut(root).despawn();
        app.world_mut().flush();
        assert!(app.world().resource::<Tasks>().0.is_empty(), "hide must not cancel");
        assert_eq!(app.world().resource::<CatalogUpdateUi>().operations.len(), 2);
    }
    show(&mut app, first.target.clone());
    let session = app.world().resource::<CatalogUpdateUi>().session.clone().unwrap();
    app.world_mut().trigger(CatalogDialogAction {
        session,
        operation_id: "a".into(),
        revision: 2,
        action: ReviewAction::Decide(CatalogUpdateDecision::KeepRemaining),
    });
    app.world_mut().flush();
    let mut task = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
    let root = app
        .world_mut()
        .query_filtered::<Entity, With<CatalogUpdateDialogState>>()
        .single(app.world())
        .unwrap();
    app.world_mut().entity_mut(root).despawn();
    app.world_mut().flush();
    let mut fetching = first.clone();
    fetching.revision = 3;
    fetching.phase = CatalogUpdatePhase::Fetching;
    let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
    let run = task.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx });
    let respond = async {
        let Ivk::DecideCatalogUpdate(reply, request) = rx.recv().await.unwrap() else {
            panic!("decide");
        };
        assert_eq!(request.operation_id, "a");
        assert_eq!(request.decision, CatalogUpdateDecision::KeepRemaining);
        reply.send(Ok(fetching.clone())).unwrap();
    };
    let (result, ()) = tokio::join!(run, respond);
    result.unwrap().apply(app.world_mut());
    assert!(app.world().resource::<CatalogUpdateUi>().session.is_none());
    show(&mut app, first.target.clone());
    let session = app.world().resource::<CatalogUpdateUi>().session.clone().unwrap();
    app.world_mut().trigger(CatalogDialogAction {
        session,
        operation_id: "a".into(),
        revision: 3,
        action: ReviewAction::Stop,
    });
    app.world_mut().flush();
    let mut task = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
    let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
    let run = task.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx });
    let respond = async {
        let Ivk::CancelCatalogUpdate(reply, request) = rx.recv().await.unwrap() else {
            panic!("stop");
        };
        assert_eq!(request.operation_id, "a");
        fetching.revision = 4;
        fetching.phase = CatalogUpdatePhase::Aborted;
        reply.send(Ok(Some(fetching))).unwrap();
    };
    let (result, ()) = tokio::join!(run, respond);
    result.unwrap().apply(app.world_mut());
    let ui = app.world().resource::<CatalogUpdateUi>();
    assert_eq!(ui.current().unwrap().phase, CatalogUpdatePhase::Aborted);
    assert_eq!(ui.operations.iter().find(|view| view.operation_id == "b"), Some(&other));
}

#[test]
fn catalog_update_deep_list_selection_shows_only_detail_and_resets_scroll_on_return() {
    let mut app = app();
    let mut reviewing = view("large-review", 1, CatalogUpdatePhase::Reviewing);
    reviewing.differences = (0..200)
        .map(|index| {
            let mut current = CatalogMetadata::default();
            current.meta.title = format!("Review track {index:03}");
            let mut incoming = current.clone();
            incoming.meta.title.push_str(" updated");
            CatalogMetadataDifference {
                music_id: lianyin_share::structs::music::MusicId::new(),
                remote_music_id: lianyin_share::structs::music::MusicId::new(),
                current,
                incoming,
                known_empty_groups: vec![],
                groups: vec![CatalogGroupDifference {
                    group: MetadataGroup::Title,
                    protected: false,
                }],
            }
        })
        .collect();
    let target = reviewing.target.clone();
    app.world_mut().trigger(PresentCatalogUpdate(reviewing));
    show(&mut app, target);
    app.update();
    let root = app
        .world_mut()
        .query_filtered::<Entity, With<CatalogUpdateDialogState>>()
        .single(app.world())
        .unwrap();
    let batch = app.world().resource::<I18n>().t("catalog-update-accept-all");
    let batch_text = app
        .world_mut()
        .query::<(Entity, &Text)>()
        .iter(app.world())
        .find(|(_, text)| text.0 == batch)
        .unwrap()
        .0;
    let first_text = app
        .world_mut()
        .query::<(Entity, &Text)>()
        .iter(app.world())
        .find(|(_, text)| text.0 == "Review track 000")
        .unwrap()
        .0;
    let panel = app.world().get::<ChildOf>(root).unwrap().parent();
    let footer = app.world().get::<ds::DialogShell>(panel).unwrap().footer;
    let ancestors = |app: &mut App, entity| {
        app.world_mut()
            .query::<&ChildOf>()
            .query(app.world())
            .iter_ancestors(entity)
            .collect::<Vec<_>>()
    };
    assert!(
        ancestors(&mut app, batch_text).contains(&footer),
        "batch actions remain in the fixed footer"
    );
    assert!(
        ancestors(&mut app, first_text).contains(&root),
        "the long list belongs to the scroll body"
    );
    app.world_mut()
        .entity_mut(root)
        .insert(ScrollPosition(Vec2::new(0.0, 900.0)));
    let last = app
        .world_mut()
        .query::<(Entity, &Name)>()
        .iter(app.world())
        .find_map(|(entity, name)| (name.as_str() == "catalog_review_track_199").then_some(entity))
        .unwrap();
    app.world_mut().trigger(TapActivate { entity: last });
    app.update();
    assert_eq!(app.world().get::<ScrollPosition>(root).unwrap().y, 0.0);
    assert!(
        !app.world_mut()
            .query::<&Text>()
            .iter(app.world())
            .any(|text| text.0 == "Review track 000"),
        "detail stage does not retain the 200-row list"
    );
    assert!(
        app.world_mut()
            .query::<&Text>()
            .iter(app.world())
            .any(|text| text.0.contains("Review track 199 updated"))
    );
    let back = app
        .world_mut()
        .query::<(Entity, &Name)>()
        .iter(app.world())
        .find_map(|(entity, name)| (name.as_str() == "catalog_update_back_list").then_some(entity))
        .unwrap();
    app.world_mut()
        .entity_mut(root)
        .insert(ScrollPosition(Vec2::new(0.0, 100.0)));
    app.world_mut().trigger(TapActivate { entity: back });
    app.update();
    assert_eq!(app.world().get::<ScrollPosition>(root).unwrap().y, 0.0);
    assert!(
        app.world_mut()
            .query::<&Text>()
            .iter(app.world())
            .any(|text| text.0 == "Review track 000")
    );
    assert!(
        !app.world_mut()
            .query::<&Text>()
            .iter(app.world())
            .any(|text| text.0.contains("Review track 199 updated"))
    );
}

#[test]
fn catalog_update_retained_card_uses_confirmed_source_reason_before_waiting_status() {
    use lianyin_share::structs::{
        library::Library,
        sharing::{AvailabilityState, ContentSource, ContentSyncState, FavoriteAccessState, FavoriteSourceState},
    };
    let mut app = app();
    let i18n = app.world().resource::<I18n>().clone();
    let widget =
        crate::ui::widget::lib_item::WidgetLibItem::for_test(app.world().resource::<ResSvgIcons>().icons.clone());
    let mut library = Library::empty("retained-source".into());
    library.private.source = Some(ContentSource {
        content_sync_state: ContentSyncState::Dirty,
        ..default()
    });
    let card = app
        .world_mut()
        .spawn(widget.new_local(library.clone(), "", &i18n, None))
        .id();
    app.update();
    for (source_state, access_state, availability_state, expected) in [
        (
            FavoriteSourceState::SourceDeleted,
            FavoriteAccessState::Allowed,
            AvailabilityState::Reachable,
            "Source deleted",
        ),
        (
            FavoriteSourceState::NotShared,
            FavoriteAccessState::Allowed,
            AvailabilityState::Reachable,
            "No longer shared",
        ),
        (
            FavoriteSourceState::Available,
            FavoriteAccessState::AccessRevoked,
            AvailabilityState::Reachable,
            "Access revoked",
        ),
        (
            FavoriteSourceState::Available,
            FavoriteAccessState::PermissionDenied,
            AvailabilityState::Reachable,
            "Permission denied",
        ),
        (
            FavoriteSourceState::Available,
            FavoriteAccessState::Allowed,
            AvailabilityState::SourceOffline,
            "Source offline",
        ),
    ] {
        library.private.source = Some(ContentSource {
            source_state,
            access_state,
            availability_state,
            content_sync_state: ContentSyncState::Dirty,
            ..default()
        });
        crate::ui::widget::lib_item::patch_local_library_card(app.world_mut(), card, &library, "", &i18n, None);
        app.update();
        let status = app
            .world_mut()
            .query_filtered::<&Text, With<CatalogTargetStatus>>()
            .single(app.world())
            .unwrap();
        assert_eq!(status.0, expected);
    }
}

#[tokio::test]
async fn catalog_update_start_waits_for_backend_then_exposes_only_actual_changes() {
    use lianyin_share::structs::{
        emit::{FavoriteContentUpdateKind, FavoritedContentUpdatedMsg},
        invoke::Ivk,
        sharing::{AvailabilityState, ContentSource, FavoritedSyncMetaDto, SharedContentMode, SharedContentType},
    };
    let mut app = app();
    let target = CatalogUpdateTarget::Library("a".into());
    let i18n = app.world().resource::<I18n>().clone();
    let source = ContentSource {
        origin_endpoint_id: "peer".into(),
        origin_id: "remote-a".into(),
        mode: SharedContentMode::Favorited,
        availability_state: AvailabilityState::SourceOffline,
        ..default()
    };
    let start = app
        .world_mut()
        .spawn(target_panel::start_button(target.clone(), Some(source.clone()), &i18n))
        .id();
    app.world_mut()
        .spawn(target_panel::summary(target.clone(), Some(source), i18n));
    app.update();
    let mut read = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
    let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
    let responder = tokio::spawn(async move {
        let Some(Ivk::GetCatalogUpdate(reply, _)) = rx.recv().await else {
            panic!("summary reads the current operation")
        };
        reply.send(Ok(None)).unwrap();
    });
    let mut queue = read.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx })
        .await
        .unwrap();
    responder.await.unwrap();
    queue.apply(app.world_mut());
    app.update();
    assert_eq!(
        app.world().get::<Node>(start).unwrap().display,
        Display::Flex,
        "old offline status must allow manual retry"
    );
    app.world_mut().trigger(crate::ui::ui_event::FavoritedContentChanged(
        FavoritedContentUpdatedMsg {
            update_kind: FavoriteContentUpdateKind::SyncMetaChanged,
            content_type: SharedContentType::Library,
            local_musiclist_id: None,
            origin_endpoint_id: "peer".into(),
            origin_id: "remote-a".into(),
            favorite: None,
            sync_meta: Some(FavoritedSyncMetaDto::default()),
            track_resolution: None,
        },
    ));
    app.update();
    assert_eq!(
        app.world().get::<Node>(start).unwrap().display,
        Display::Flex,
        "the open window uses source recovery without remounting controls"
    );
    app.world_mut().trigger(ui_widget::TapActivate { entity: start });
    app.world_mut().trigger(ui_widget::TapActivate { entity: start });
    app.world_mut().flush();
    app.update();
    assert_eq!(
        app.world().resource::<Tasks>().0.len(),
        1,
        "one admission while Invoke is pending"
    );
    assert_eq!(app.world().get::<Node>(start).unwrap().display, Display::None);
    assert_eq!(
        app.world_mut()
            .query::<&ui_widget::DialogOverlay>()
            .iter(app.world())
            .count(),
        0
    );
    let mut task = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
    let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
    let mut fetching = view("a", 1, CatalogUpdatePhase::Fetching);
    let response = fetching.clone();
    let responder = tokio::spawn(async move {
        let Some(Ivk::StartCatalogUpdate(reply, request)) = rx.recv().await else {
            panic!("generated start Invoke")
        };
        assert_eq!(request.target, CatalogUpdateTarget::Library("a".into()));
        reply.send(Ok(response)).unwrap();
    });
    let mut queue = task.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx })
        .await
        .unwrap();
    responder.await.unwrap();
    queue.apply(app.world_mut());
    app.update();
    assert_eq!(
        app.world().resource::<CatalogUpdateUi>().operations[0].phase,
        CatalogUpdatePhase::Fetching
    );
    assert!(
        !app.world_mut()
            .query::<&Name>()
            .iter(app.world())
            .any(|name| name.as_str() == "catalog-update-view-changes")
    );
    assert!(
        !app.world_mut()
            .query::<&Name>()
            .iter(app.world())
            .any(|name| name.as_str() == "catalog-update-view-details")
    );
    fetching.revision = 2;
    fetching.phase = CatalogUpdatePhase::Reviewing;
    fetching.differences.push(CatalogMetadataDifference {
        music_id: MusicId::new(),
        remote_music_id: MusicId::new(),
        current: CatalogMetadata::default(),
        incoming: CatalogMetadata::default(),
        known_empty_groups: vec![],
        groups: vec![CatalogGroupDifference {
            group: MetadataGroup::Title,
            protected: false,
        }],
    });
    app.world_mut().trigger(CatalogUpdateChanged(fetching.clone()));
    app.update();
    assert_eq!(
        app.world().resource::<CatalogUpdateUi>().operations[0].phase,
        CatalogUpdatePhase::Reviewing
    );
    assert_eq!(
        app.world().resource::<CatalogUpdateUi>().operations[0]
            .differences
            .len(),
        1
    );
    assert_eq!(
        app.world_mut()
            .query::<&ui_widget::DialogOverlay>()
            .iter(app.world())
            .count(),
        0,
        "changes never open a window automatically"
    );
    fetching.revision = 3;
    fetching.phase = CatalogUpdatePhase::Finished;
    fetching.enumeration_complete = true;
    fetching.differences.clear();
    app.world_mut().trigger(CatalogUpdateChanged(fetching));
    app.update();
    assert!(
        !app.world_mut().query::<&Name>().iter(app.world()).any(
            |name| name.as_str() == "catalog-update-view-changes" || name.as_str() == "catalog-update-view-details"
        )
    );
}

#[tokio::test]
async fn catalog_review_drafts_survive_close_and_submit_one_revision_bound_track() {
    use lianyin_share::structs::invoke::Ivk;
    let mut app = app();
    let remote = MusicId::new();
    let other_remote = MusicId::new();
    let mut reviewing = view("draft", 7, CatalogUpdatePhase::Reviewing);
    reviewing.differences.push(CatalogMetadataDifference {
        music_id: MusicId::new(),
        remote_music_id: remote.clone(),
        current: CatalogMetadata::default(),
        incoming: CatalogMetadata::default(),
        known_empty_groups: vec![],
        groups: vec![
            CatalogGroupDifference {
                group: MetadataGroup::Title,
                protected: false,
            },
            CatalogGroupDifference {
                group: MetadataGroup::Genre,
                protected: true,
            },
        ],
    });
    reviewing.differences.push(CatalogMetadataDifference {
        music_id: MusicId::new(),
        remote_music_id: other_remote.clone(),
        current: CatalogMetadata::default(),
        incoming: CatalogMetadata::default(),
        known_empty_groups: vec![],
        groups: vec![CatalogGroupDifference {
            group: MetadataGroup::Title,
            protected: false,
        }],
    });
    app.world_mut().trigger(PresentCatalogUpdate(reviewing.clone()));
    show(&mut app, reviewing.target.clone());
    app.world_mut().resource_mut::<CatalogUpdateUi>().track_index = 0;
    app.update();
    assert!(app.world().resource::<Tasks>().0.is_empty());
    let before_choice: Vec<_> = app
        .world_mut()
        .query::<(Entity, &Name)>()
        .iter(app.world())
        .filter_map(|(entity, name)| name.as_str().starts_with("catalog_compare_").then_some(entity))
        .collect();
    let session = app.world().resource::<CatalogUpdateUi>().session.clone().unwrap();
    app.world_mut().trigger(CatalogDialogAction {
        session: session.clone(),
        operation_id: "draft".into(),
        revision: 7,
        action: ReviewAction::Choose(CatalogGroupChoice {
            remote_music_id: other_remote.clone(),
            group: MetadataGroup::Title,
            accept: false,
        }),
    });
    for (group, accept) in [(MetadataGroup::Title, true), (MetadataGroup::Genre, false)] {
        app.world_mut().trigger(CatalogDialogAction {
            session: session.clone(),
            operation_id: "draft".into(),
            revision: 7,
            action: ReviewAction::Choose(CatalogGroupChoice {
                remote_music_id: remote.clone(),
                group,
                accept,
            }),
        });
    }
    app.world_mut().flush();
    assert!(
        app.world().resource::<Tasks>().0.is_empty(),
        "choosing a side does not write metadata"
    );
    app.update();
    assert!(!before_choice.is_empty());
    for entity in &before_choice {
        assert!(
            app.world().get_entity(*entity).is_ok(),
            "choosing a side preserves comparison nodes"
        );
    }
    let selected = before_choice
        .iter()
        .filter(|entity| app.world().get::<bevy::ui::Checked>(**entity).is_some());
    let mut selected: Vec<_> = selected
        .map(|entity| app.world().get::<Name>(*entity).unwrap().as_str())
        .collect();
    selected.sort_unstable();
    assert_eq!(
        selected,
        ["catalog_compare_genre_local", "catalog_compare_title_remote"]
    );
    app.world_mut()
        .resource_mut::<CatalogUpdateUi>()
        .busy
        .insert("draft".into());
    app.update();
    for entity in &before_choice {
        assert!(app.world().get::<bevy::ui::InteractionDisabled>(*entity).is_some());
    }
    app.world_mut().resource_mut::<CatalogUpdateUi>().busy.remove("draft");
    app.update();
    for entity in &before_choice {
        assert!(app.world().get::<bevy::ui::InteractionDisabled>(*entity).is_none());
    }
    let choice = app
        .world_mut()
        .query::<(Entity, &Name)>()
        .iter(app.world())
        .find_map(|(entity, name)| (name.as_str() == "catalog_compare_title_local").then_some(entity))
        .unwrap();
    app.world_mut()
        .trigger(PresentCatalogUpdate(view("other", 1, CatalogUpdatePhase::Fetching)));
    app.update();
    assert!(
        app.world().get_entity(choice).is_ok(),
        "unrelated background updates preserve the active comparison controls"
    );
    let root = app
        .world_mut()
        .query_filtered::<Entity, With<ui_widget::DialogOverlay>>()
        .single(app.world())
        .unwrap();
    app.world_mut().entity_mut(root).despawn();
    app.world_mut().flush();
    show(&mut app, reviewing.target.clone());
    app.world_mut().resource_mut::<CatalogUpdateUi>().track_index = 0;
    app.update();
    let session = app.world().resource::<CatalogUpdateUi>().session.clone().unwrap();
    app.world_mut().trigger(CatalogDialogAction {
        session,
        operation_id: "draft".into(),
        revision: 7,
        action: ReviewAction::SubmitTrack(remote.clone()),
    });
    app.world_mut().flush();
    assert_eq!(app.world().resource::<Tasks>().0.len(), 1);
    let root = app
        .world_mut()
        .query_filtered::<Entity, With<ui_widget::DialogOverlay>>()
        .single(app.world())
        .unwrap();
    app.world_mut().entity_mut(root).despawn();
    app.world_mut().flush();
    show(&mut app, reviewing.target.clone());
    app.world_mut().resource_mut::<CatalogUpdateUi>().track_index = 0;
    app.update();
    let new_session = app.world().resource::<CatalogUpdateUi>().session.clone().unwrap();
    app.world_mut().trigger(CatalogDialogAction {
        session: new_session.clone(),
        operation_id: "draft".into(),
        revision: 7,
        action: ReviewAction::SubmitTrack(remote.clone()),
    });
    app.world_mut().flush();
    assert_eq!(
        app.world().resource::<Tasks>().0.len(),
        1,
        "closing cannot release an in-flight metadata commit"
    );
    let mut task = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
    let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
    let responder = tokio::spawn(async move {
        let Some(Ivk::DecideCatalogUpdate(reply, request)) = rx.recv().await else {
            panic!("one actual group decision Invoke")
        };
        assert_eq!(request.operation_id, "draft");
        assert_eq!(request.view_revision, 7);
        assert_eq!(
            request.decision,
            CatalogUpdateDecision::Groups(vec![
                CatalogGroupChoice {
                    remote_music_id: remote.clone(),
                    group: MetadataGroup::Title,
                    accept: true
                },
                CatalogGroupChoice {
                    remote_music_id: remote,
                    group: MetadataGroup::Genre,
                    accept: false
                }
            ])
        );
        reviewing.revision = 8;
        reviewing.differences.remove(0);
        reply.send(Ok(reviewing)).unwrap();
    });
    let mut queue = task.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx })
        .await
        .unwrap();
    responder.await.unwrap();
    queue.apply(app.world_mut());
    app.update();
    let ui = app.world().resource::<CatalogUpdateUi>();
    assert_eq!(ui.operations[0].phase, CatalogUpdatePhase::Reviewing);
    assert!(ui.busy.is_empty());
    assert_eq!(
        ui.session.as_deref(),
        Some(new_session.as_str()),
        "the older window cannot close the reopened viewer"
    );
    app.world_mut().trigger(CatalogDialogAction {
        session: new_session,
        operation_id: "draft".into(),
        revision: 8,
        action: ReviewAction::SubmitTrack(other_remote.clone()),
    });
    app.world_mut().flush();
    assert_eq!(
        app.world().resource::<Tasks>().0.len(),
        1,
        "submitting one track preserves the other track's unchanged staged choice"
    );
    let mut task = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
    let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
    let responder = tokio::spawn(async move {
        let Some(Ivk::DecideCatalogUpdate(reply, request)) = rx.recv().await else {
            panic!("second track commit")
        };
        assert_eq!(request.view_revision, 8);
        assert_eq!(
            request.decision,
            CatalogUpdateDecision::Groups(vec![CatalogGroupChoice {
                remote_music_id: other_remote,
                group: MetadataGroup::Title,
                accept: false,
            }])
        );
        reply.send(Ok(view("draft", 9, CatalogUpdatePhase::Fetching))).unwrap();
    });
    let mut queue = task.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx })
        .await
        .unwrap();
    responder.await.unwrap();
    queue.apply(app.world_mut());
    app.update();
    assert_eq!(
        app.world().resource::<CatalogUpdateUi>().operations[0].phase,
        CatalogUpdatePhase::Fetching
    );
}

// T2: this fixture is checked against the actual backend notification producer
// in notify_sharing_library_dirty_emits_with_automatic_updates_disabled.
// Here it traverses Emit ingress and the real retained-control observers.
#[tokio::test]
async fn catalog_update_library_dirty_wire_replaces_stale_completion_in_place() {
    use lianyin_share::structs::{
        emit::{Emt, FavoritedContentUpdatedMsg},
        sharing::{ContentSource, ContentSyncState, SharedContentMode},
    };
    let mut app = app();
    let (emt_tx, emt_rx) = tokio::sync::mpsc::unbounded_channel();
    let (ivk_tx, _ivk_rx) = tokio::sync::mpsc::channel(1);
    app.insert_resource(crate::ResourceClientCtx {
        invoke_sender: crate::invoke_sender::InvokeSender { ivk_tx },
        emt_rx,
        rt: tokio::runtime::Handle::current(),
    })
    .init_resource::<crate::ui::player_state_cache::PlayerStateCache>()
    .add_plugins(crate::emit_handler::EmitHandlerPlugin);
    let i18n = app.world().resource::<I18n>().clone();
    let source = ContentSource {
        origin_endpoint_id: "fixture-peer".into(),
        origin_id: "remote-library".into(),
        mode: SharedContentMode::Favorited,
        auto_update: false,
        ..default()
    };
    let target = CatalogUpdateTarget::Library("a".into());
    let status = app
        .world_mut()
        .spawn(target_status(target.clone(), Some(source.clone()), &i18n))
        .id();
    let unrelated = app
        .world_mut()
        .spawn(target_status(
            CatalogUpdateTarget::Musiclist("a".into()),
            Some(source.clone()),
            &i18n,
        ))
        .id();
    let start = app
        .world_mut()
        .spawn(target_panel::start_button(target.clone(), Some(source), &i18n))
        .id();
    let mut finished = view("a", 3, CatalogUpdatePhase::Finished);
    finished.enumeration_complete = true;
    app.world_mut()
        .resource_mut::<CatalogUpdateUi>()
        .operations
        .push_back(finished);
    app.update();
    assert_eq!(app.world().get::<Text>(status).unwrap().0, "Metadata update complete");
    let notice: FavoritedContentUpdatedMsg = serde_json::from_str(include_str!(
        "../../../../../share/tests/fixtures/library_dirty_notification.json"
    ))
    .unwrap();
    emt_tx.send(Emt::FavoritedContentUpdated(notice.clone())).unwrap();
    app.update();
    app.update();
    assert_eq!(app.world().get::<Text>(status).unwrap().0, "Waiting to update");
    assert_eq!(app.world().get::<Node>(start).unwrap().display, Display::Flex);
    assert_eq!(app.world().get::<Text>(unrelated).unwrap().0, "Update complete");
    assert_eq!(
        app.world()
            .get::<CatalogTargetStatus>(status)
            .unwrap()
            .source
            .as_ref()
            .unwrap()
            .content_sync_state,
        ContentSyncState::Dirty
    );
    assert!(
        app.world().resource::<CatalogUpdateUi>().operations.is_empty(),
        "old completion must not mask Dirty"
    );

    // Dirty can also arrive while the same operation is fetching or reviewing.
    // Keep the active work/choices, then reject its obsolete partial result.
    for (id, phase) in [
        ("fetching", CatalogUpdatePhase::Fetching),
        ("reviewing", CatalogUpdatePhase::Reviewing),
    ] {
        let mut active = view(id, 1, phase);
        active.target = target.clone();
        let choice = CatalogGroupChoice {
            remote_music_id: MusicId::new(),
            group: MetadataGroup::Title,
            accept: true,
        };
        if phase == CatalogUpdatePhase::Reviewing {
            active.differences.push(CatalogMetadataDifference {
                music_id: MusicId::new(),
                remote_music_id: choice.remote_music_id.clone(),
                current: CatalogMetadata::default(),
                incoming: CatalogMetadata::default(),
                known_empty_groups: Vec::new(),
                groups: vec![CatalogGroupDifference {
                    group: MetadataGroup::Title,
                    protected: false,
                }],
            });
        }
        app.world_mut().trigger(PresentCatalogUpdate(active.clone()));
        show(&mut app, target.clone());
        let session = app.world().resource::<CatalogUpdateUi>().session.clone().unwrap();
        if phase == CatalogUpdatePhase::Reviewing {
            app.world_mut().trigger(CatalogDialogAction {
                session: session.clone(),
                operation_id: id.into(),
                revision: 1,
                action: ReviewAction::Choose(choice.clone()),
            });
        }
        app.update();
        emt_tx.send(Emt::FavoritedContentUpdated(notice.clone())).unwrap();
        app.update();
        app.update();
        assert_eq!(app.world().resource::<CatalogUpdateUi>().current(), Some(&active));
        if phase == CatalogUpdatePhase::Reviewing {
            assert_eq!(app.world().resource::<CatalogUpdateUi>().drafts[id].1, vec![choice]);
        }
        assert!(app.world().get::<bevy::ui::InteractionDisabled>(start).is_some());
        let mut partial = active;
        partial.revision = 2;
        partial.phase = CatalogUpdatePhase::Finished;
        partial.differences.clear();
        partial.counts.failed = 1;
        partial.failed_scopes.push(CatalogUpdateFailedScope {
            kind: CatalogUpdateFailedScopeKind::Details,
            display_name: "Track".into(),
            count: 1,
        });
        emt_tx.send(Emt::CatalogUpdateChanged(partial.clone())).unwrap();
        app.update();
        app.update();
        assert_eq!(app.world().get::<Text>(status).unwrap().0, "Waiting to update");
        assert!(app.world().get::<bevy::ui::InteractionDisabled>(start).is_none());
        assert!(app.world().resource::<CatalogUpdateUi>().current().is_none());
        assert!(
            !app.world_mut()
                .query::<&Text>()
                .iter(app.world())
                .any(|text| text.0 == "Retry affected ranges"),
            "the open dialog cannot offer a retry for an obsolete observation"
        );
        // A delayed Invoke reply must not reinstall the retired operation.
        app.world_mut().trigger(PresentCatalogUpdate(partial));
        assert!(app.world().resource::<CatalogUpdateUi>().current().is_none());
    }
    app.world_mut().resource_mut::<Tasks>().0.clear();
    app.world_mut().trigger(StartCatalogUpdate(target.clone()));
    app.world_mut().flush();
    let mut task = app
        .world_mut()
        .resource_mut::<Tasks>()
        .0
        .pop()
        .expect("new update remains available");
    let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
    let responder = tokio::spawn(async move {
        let Some(lianyin_share::structs::invoke::Ivk::StartCatalogUpdate(reply, request)) = ivk_rx.recv().await else {
            panic!("expected generated start Invoke")
        };
        assert_eq!(request.target, target);
        let mut next = view("new", 1, CatalogUpdatePhase::Fetching);
        next.target = target;
        reply.send(Ok(next)).unwrap();
    });
    let mut queue = task.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx })
        .await
        .unwrap();
    responder.await.unwrap();
    queue.apply(app.world_mut());
    assert_eq!(
        app.world()
            .resource::<CatalogUpdateUi>()
            .current()
            .unwrap()
            .operation_id,
        "new"
    );
}

// T2: the real initial Get and delayed CQ cross an incoming operation Emit.
// A pure cache test would not cover which snapshot the async callback removes.
#[tokio::test]
async fn catalog_update_late_empty_status_snapshot_preserves_new_partial_result() {
    for new_result_arrives in [false, true] {
        let mut app = app();
        let i18n = app.world().resource::<I18n>().clone();
        let mut old = view("old", 1, CatalogUpdatePhase::Finished);
        old.enumeration_complete = true;
        let target = old.target.clone();
        app.world_mut().trigger(PresentCatalogUpdate(old));
        app.world_mut().spawn(target_status(target.clone(), None, &i18n));
        show(&mut app, target.clone());
        app.update();
        let mut task = app
            .world_mut()
            .resource_mut::<Tasks>()
            .0
            .pop()
            .expect("initial status read");
        let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
        let expected_target = target.clone();
        let responder = tokio::spawn(async move {
            let Some(lianyin_share::structs::invoke::Ivk::GetCatalogUpdate(reply, request)) = ivk_rx.recv().await
            else {
                panic!("expected generated Get Invoke")
            };
            assert_eq!(request.target, expected_target);
            reply.send(Ok(None)).unwrap();
        });
        let mut queue = task.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx })
            .await
            .unwrap();
        responder.await.unwrap();
        let mut latest = view("new", 2, CatalogUpdatePhase::Finished);
        latest.target = target;
        latest.counts.failed = 1;
        latest.enumeration_complete = true;
        latest.failed_scopes.push(CatalogUpdateFailedScope {
            kind: CatalogUpdateFailedScopeKind::Details,
            display_name: "Track".into(),
            count: 1,
        });
        if new_result_arrives {
            app.world_mut().trigger(CatalogUpdateChanged(latest.clone()));
            app.update();
        }
        queue.apply(app.world_mut());
        app.update();
        if new_result_arrives {
            assert_eq!(app.world().resource::<CatalogUpdateUi>().current(), Some(&latest));
            app.world_mut().trigger(PresentCatalogUpdate(latest.clone()));
            assert_eq!(app.world().resource::<CatalogUpdateUi>().current(), Some(&latest));
            assert!(
                app.world_mut()
                    .query::<&Text>()
                    .iter(app.world())
                    .any(|text| text.0 == "Retry affected ranges")
            );
        } else {
            assert!(
                app.world().resource::<CatalogUpdateUi>().current().is_none(),
                "an unchanged expired result still clears"
            );
        }
    }
}

#[tokio::test]
async fn library_update_summary_stops_reviewing_once_and_keeps_real_failures_distinct() {
    // T2: the management summary and the shared cancel consumer must agree on
    // the target operation, including waiting-for-choices and duplicate taps.
    use lianyin_share::structs::{catalog_metadata::CatalogUpdateFailure, invoke::Ivk};
    let mut app = app();
    let mut reviewing = view("external-root", 3, CatalogUpdatePhase::Reviewing);
    reviewing.source = lianyin_share::structs::catalog_metadata::CatalogUpdateSource::External {
        library_id: "external-root".into(),
    };
    let i18n = app.world().resource::<I18n>().clone();
    app.world_mut()
        .spawn(target_panel::summary(reviewing.target.clone(), None, i18n));
    app.update();
    let mut read = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
    let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
    let run = read.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx });
    let respond = async {
        let Some(Ivk::GetCatalogUpdate(reply, request)) = rx.recv().await else {
            panic!("summary reopens current target")
        };
        assert_eq!(request.target, reviewing.target);
        reply.send(Ok(Some(reviewing.clone()))).unwrap();
    };
    let (result, ()) = tokio::join!(run, respond);
    result.unwrap().apply(app.world_mut());
    app.update();
    app.update();
    let stop = app
        .world_mut()
        .query::<(Entity, &Name)>()
        .iter(app.world())
        .find_map(|(entity, name)| (name.as_str() == "catalog-update-stop-short").then_some(entity))
        .expect("waiting for choices can stop in the management summary");
    app.world_mut().trigger(TapActivate { entity: stop });
    app.world_mut().trigger(TapActivate { entity: stop });
    app.update();
    assert!(
        app.world()
            .resource::<CatalogUpdateUi>()
            .stopping
            .contains("external-root")
    );
    assert!(
        app.world_mut()
            .query::<&Text>()
            .iter(app.world())
            .any(|text| text.as_str() == "Stopping update…")
    );
    let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<Tasks>().0);
    assert_eq!(tasks.len(), 1);
    let mut stop = tasks.pop().unwrap();
    let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
    let run = stop.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx });
    let respond = async {
        let Some(Ivk::CancelCatalogUpdate(reply, request)) = rx.recv().await else {
            panic!("cancel same catalog operation")
        };
        assert_eq!(request.operation_id, "external-root");
        reviewing.phase = CatalogUpdatePhase::Aborted;
        reviewing.revision = 4;
        reviewing.failure = Some(CatalogUpdateFailure::Cancelled);
        reply.send(Ok(Some(reviewing.clone()))).unwrap();
    };
    let (result, ()) = tokio::join!(run, respond);
    result.unwrap().apply(app.world_mut());
    app.update();
    assert!(
        app.world_mut()
            .query::<&Text>()
            .iter(app.world())
            .any(|text| text.as_str() == "Update stopped")
    );
    reviewing.revision = 5;
    reviewing.failure = Some(CatalogUpdateFailure::FetchFailed);
    app.world_mut().trigger(CatalogUpdateChanged(reviewing));
    app.update();
    assert!(
        !app.world_mut()
            .query::<&Text>()
            .iter(app.world())
            .any(|text| text.as_str() == "Update stopped")
    );
}

#[test]
fn removed_library_scope_retires_only_matching_comparison_and_ignores_late_operation_reply() {
    use crate::ui::ui_event::CatalogScopeChanged;
    use lianyin_share::structs::emit::CatalogScopeChangedMsg;
    let mut app = app();
    let reviewing = view("removed-root", 2, CatalogUpdatePhase::Reviewing);
    app.world_mut().trigger(PresentCatalogUpdate(reviewing.clone()));
    app.world_mut().trigger(PresentCatalogUpdate(view(
        "removed-child",
        2,
        CatalogUpdatePhase::Reviewing,
    )));
    app.world_mut().trigger(PresentCatalogUpdate(view(
        "other-root",
        2,
        CatalogUpdatePhase::Reviewing,
    )));
    show(&mut app, reviewing.target.clone());
    app.world_mut()
        .trigger(CatalogScopeChanged(CatalogScopeChangedMsg::default()));
    app.world_mut().flush();
    assert!(
        app.world().resource::<Tasks>().0.is_empty(),
        "ordinary scope updates do not query candidate existence"
    );
    app.world_mut().trigger(CatalogScopeChanged(CatalogScopeChangedMsg {
        removed_library_ids: vec!["removed-root".into(), "removed-child".into(), "removed-root".into()],
        ..default()
    }));
    app.world_mut().flush();
    app.world_mut().trigger(PresentCatalogUpdate(reviewing));
    let ui = app.world().resource::<CatalogUpdateUi>();
    assert_eq!(ui.operations.len(), 1);
    assert_eq!(
        ui.operations[0].target,
        CatalogUpdateTarget::Library("other-root".into())
    );
    assert!(ui.current().is_none());
    assert!(
        app.world().resource::<Tasks>().0.is_empty(),
        "committed removal needs no confirmation read"
    );
}
