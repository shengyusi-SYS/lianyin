//! T2: CLI -> generated Invoke -> real Handler/AppDb and isolated HTTP source.
//! Adapter-only tests cannot prove that a saved connection is manageable before
//! any library exists. Reuse the existing handler and protocol fixtures.
use std::sync::Arc;

use lianyin_share::structs::external_source::ExternalSourceKind;
use lianyin_share::structs::{catalog_metadata::CatalogUpdatePhase, emit::Emt, library::Library};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::remove_library_tests::Context;
use crate::{
    cli::{
        contract::{CLI_SCHEMA_VERSION, CliRequest, CliResponse},
        dispatcher::CliDispatcher,
        invoke_client::InvokeClient,
    },
    external_source::{ExternalSourceProfile, tests::ProtocolFixture},
    invoke_handler::InvokeHandler,
    music_player::HermeticPlaybackFixture,
};

async fn call(dispatcher: &CliDispatcher, command: Value) -> CliResponse {
    let command = serde_json::from_value(command).expect("CLI source contract must be available");
    dispatcher
        .dispatch(CliRequest {
            schema_version: CLI_SCHEMA_VERSION,
            profile_hash: "cli-release-test".into(),
            request_id: Uuid::now_v7().to_string(),
            command,
        })
        .await
}

// T2: exercise the generated Invoke and real Handler stop gate. Enumeration is
// parked at its existing activity boundary; discovery/worker draining is tested
// through the real scanner separately.
#[tokio::test]
async fn cli_release_local_scan_stop_routes_to_owner_and_rejects_stale_activity() {
    let folder = tempfile::tempdir().unwrap();
    let playback = HermeticPlaybackFixture::spawn().await.unwrap();
    let context = Context::new_with_controller("cli-scan-stop", playback.controller()).await;
    let root = Library::new("stop-root".into(), folder.path()).unwrap();
    context.handler.db.create_library(&root).unwrap();
    assert!(context.handler.db.try_mark_root_scan_started(&root.meta.id).unwrap());
    let id = context.handler.scrape_scheduler.begin_accepted_scan(&root.meta.id);
    let cancel = context
        .handler
        .scrape_scheduler
        .enumeration_cancellation(&root.meta.id, &id)
        .unwrap();
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    let invoke = tokio::spawn(InvokeHandler::run_for_test(rx, Arc::new(context.handler.clone())));
    let dispatcher = CliDispatcher::activated("cli-release-test", InvokeClient::new(tx), CancellationToken::new());
    // The local root with no activity and the child both exist in the real DB.
    // A child activity must remain untouched even if its ID matches the request.
    for (name, parent, reason) in [
        ("idle-root", None, "ActivityNotFound"),
        ("child", Some(root.meta.id.clone()), "NotLocalRoot"),
    ] {
        let path = folder.path().join(name);
        std::fs::create_dir(&path).unwrap();
        let mut library = Library::new(name.into(), &path).unwrap();
        library.parent_id = parent.clone();
        context.handler.db.create_library(&library).unwrap();
        let child_id = parent
            .is_some()
            .then(|| context.handler.scrape_scheduler.begin_accepted_scan(name));
        let activity_id = child_id.as_deref().unwrap_or("unknown-activity");
        let rejected = call(
            &dispatcher,
            json!({"library": {"scan_stop": {"library_id": name, "activity_id": activity_id}}}),
        )
        .await;
        assert!(!rejected.ok);
        assert!(rejected.error.as_ref().unwrap().message.contains(reason));
        if child_id.is_some() {
            assert!(
                !context
                    .handler
                    .scrape_scheduler
                    .enumeration_cancellation(name, activity_id)
                    .unwrap()
                    .is_cancelled()
            );
        }
        assert!(!cancel.is_cancelled());
    }
    let request = |id: &str| json!({"library": {"scan_stop": {"library_id": root.meta.id, "activity_id": id}}});
    let rejected = call(&dispatcher, request("previous-activity")).await;
    assert!(!rejected.ok);
    assert!(rejected.error.as_ref().unwrap().message.contains("ActivityChanged"));
    assert!(!cancel.is_cancelled());
    let stopped = call(&dispatcher, request(&id)).await;
    assert!(stopped.ok, "{:?}", stopped.error);
    assert_eq!(stopped.data.unwrap()["Stopping"]["activity_id"], id);
    assert!(cancel.is_cancelled());
    let status = call(
        &dispatcher,
        json!({"library": {"scan_status": {"library_id": root.meta.id}}}),
    )
    .await;
    let status = status.data.unwrap();
    assert_eq!(status["activity"]["phase"], "Stopping");
    assert_eq!(status["snapshot"]["is_busy"], true);
    assert_eq!(status["activity"]["result"], Value::Null);
    drop(dispatcher);
    invoke.await.unwrap();
    drop(context);
    playback.shutdown().await.unwrap();
}

async fn update_status(dispatcher: &CliDispatcher, library_id: &str) -> Value {
    let response = call(
        dispatcher,
        json!({"update": {"status": {"target": {"Library": library_id}}}}),
    )
    .await;
    assert!(response.ok, "{:?}", response.error);
    let data = response.data.unwrap();
    assert!(
        data.get("differences").is_none(),
        "status must not attach metadata pages"
    );
    data
}

// Deterministically represent another adopted-value commit between preview and
// decision. The real DB transactions and operation owner run without a race or
// a second protocol server; the surrounding journey supplies the real Handler.
async fn stale_catalog_decisions(handler: &crate::handler::Handler, root: &str) {
    use crate::favorite_sync::catalog_update::{CatalogOperationSource, CatalogReviewChanged};
    use lianyin_share::structs::{
        catalog_metadata::{CatalogMetadata, CatalogUpdateDecision, CatalogUpdateFailure, CatalogUpdateTarget},
        invoke::DecideCatalogUpdateInvoke,
        settings::CatalogUpdatePolicy,
    };
    let resource = handler
        .db
        .external_resource(
            handler
                .db
                .external_instance_for_native(root, "native-one")
                .unwrap()
                .unwrap(),
        )
        .unwrap()
        .unwrap();
    let revision = handler.db.external_root_revision(root).unwrap().unwrap();
    for automatic in [false, true] {
        let mut incoming =
            CatalogMetadata::from(&handler.db.get_music_file_detail(&resource.music_id).unwrap().unwrap());
        incoming.meta.title = if automatic {
            "Automatic after stale"
        } else {
            "Manual after stale"
        }
        .into();
        let page = handler
            .db
            .external_metadata_page(root, revision, &[(resource.clone(), incoming.clone())], false)
            .unwrap();
        assert_eq!(page.differences.len(), 1);
        let mut concurrent = page.differences.clone();
        concurrent[0].incoming.meta.title = "Concurrent adopted title".into();
        handler
            .db
            .decide_external_metadata(root, revision, &concurrent, &CatalogUpdateDecision::AcceptRemaining)
            .unwrap();
        let (operation, created) = handler
            .favorite_sync_runtime
            .begin_catalog_operation(
                CatalogUpdateTarget::Library(root.to_owned()),
                "Stale review".into(),
                CatalogOperationSource::External {
                    root: root.to_owned(),
                    revision,
                },
                Uuid::now_v7().to_string(),
                false,
                if automatic {
                    CatalogUpdatePolicy::AcceptSource
                } else {
                    CatalogUpdatePolicy::Ask
                },
                None,
            )
            .unwrap();
        assert!(created);
        let review = operation
            .change(|state| {
                state.view.phase = CatalogUpdatePhase::Reviewing;
                state.view.differences = page.differences;
                Ok(())
            })
            .unwrap();
        let view = if automatic {
            handler.apply_catalog_policy(&operation).await.unwrap()
        } else {
            let stale = handler
                .decide_catalog_update(DecideCatalogUpdateInvoke {
                    operation_id: review.operation_id.clone(),
                    view_revision: review.revision,
                    decision: CatalogUpdateDecision::KeepRemaining,
                })
                .await
                .unwrap_err();
            assert!(stale.is::<CatalogReviewChanged>());
            let refreshed = handler.apply_catalog_policy(&operation).await.unwrap();
            assert_eq!(
                refreshed.phase,
                CatalogUpdatePhase::Reviewing,
                "rejected batch decision became an automatic policy"
            );
            assert!(refreshed.revision > review.revision);
            assert_eq!(refreshed.counts.kept_groups, 0);
            assert_eq!(
                handler
                    .db
                    .get_music_file_detail(&resource.music_id)
                    .unwrap()
                    .unwrap()
                    .meta
                    .title,
                "Concurrent adopted title"
            );
            handler
                .decide_catalog_update(DecideCatalogUpdateInvoke {
                    operation_id: refreshed.operation_id,
                    view_revision: refreshed.revision,
                    decision: CatalogUpdateDecision::AcceptRemaining,
                })
                .await
                .unwrap()
        };
        assert_eq!(
            view.phase,
            CatalogUpdatePhase::Fetching,
            "automatic policy must continue after DB recomparison"
        );
        assert_eq!(view.counts.accepted_groups, 1);
        assert_eq!(
            handler
                .db
                .get_music_file_detail(&resource.music_id)
                .unwrap()
                .unwrap()
                .meta
                .title,
            incoming.meta.title
        );
        operation.abort(CatalogUpdateFailure::Cancelled).unwrap();
    }
}

// T2: the real external producer must start, admit metadata and settle with
// its UI queue closed. An emitter-only test would miss the initial handoff.
// Close before add_external_library; policy changes cross CLI/Invoke/Handler.
#[tokio::test]
async fn cli_release_update_external_finishes_without_gui_notifications() {
    use lianyin_share::structs::{
        catalog_metadata::CatalogUpdateTarget,
        external_source::{AddExternalLibraryInvoke, ExternalLibraryScope, SaveExternalSourceInvoke},
        invoke::GetCatalogUpdateInvoke,
    };
    let fixture = ProtocolFixture::new(ExternalSourceKind::Navidrome).await;
    let playback = HermeticPlaybackFixture::spawn().await.unwrap();
    let mut context = Context::new_with_controller("detached-external-update", playback.controller()).await;
    context.rx.close();
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    let invoke = tokio::spawn(InvokeHandler::run_for_test(rx, Arc::new(context.handler.clone())));
    let dispatcher = CliDispatcher::activated("cli-release-test", InvokeClient::new(tx), CancellationToken::new());
    let journey = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let source = context
            .handler
            .save_external_source(SaveExternalSourceInvoke {
                name: "Detached source".into(),
                connection: fixture.connection.clone(),
            })
            .await
            .unwrap();
        let added = context
            .handler
            .add_external_library(AddExternalLibraryInvoke {
                name: "Detached library".into(),
                source_id: source.id,
                scope: ExternalLibraryScope::Navidrome { music_folder_id: None },
                auto_update: false,
            })
            .await
            .unwrap();
        assert!(!added.update_start_failed, "absent UI prevented initial update");
        let update = added.update.expect("initial operation must start");
        loop {
            let view = context
                .handler
                .get_catalog_update(GetCatalogUpdateInvoke {
                    target: CatalogUpdateTarget::Library(added.library_id.clone()),
                })
                .await
                .unwrap()
                .expect("detached operation remains queryable");
            assert_eq!(view.operation_id, update.operation_id);
            assert_ne!(view.phase, CatalogUpdatePhase::Aborted, "{view:?}");
            assert_eq!(view.counts.failed, 0, "{view:?}");
            if view.phase == CatalogUpdatePhase::Finished {
                assert!(view.enumeration_complete);
                assert_eq!(view.counts.obtained, 1);
                break;
            }
            tokio::task::yield_now().await;
        }
        let ids = context.handler.db.get_library_music_ids(&added.library_id).unwrap();
        assert_eq!(ids.len(), 1);
        assert_eq!(
            context
                .handler
                .db
                .get_music_file_detail(&ids[0])
                .unwrap()
                .unwrap()
                .meta
                .title,
            "Protocol song"
        );
        // Fresh inputs keep the existing per-source decision digest semantics:
        // changing the default must not re-offer an already rejected input.
        for (policy, incoming, expected) in [
            (None, "Default source", "Default source"),
            (Some("keep_local"), "Kept source", "Default source"),
            (Some("accept_source"), "Accepted source", "Accepted source"),
            (Some("ask"), "Ask source", "Ask source"),
            (None, "Next source", "Ask source"),
        ] {
            if let Some(policy) = policy {
                let saved = call(
                    &dispatcher,
                    json!({"settings": {"set_update_policy": {"policy": policy}}}),
                )
                .await;
                assert!(saved.ok, "{:?}", saved.error);
                assert_eq!(saved.data.unwrap()["catalog_update_policy"], policy);
            }
            *fixture.navidrome_title.lock().unwrap() = incoming.to_owned();
            let started = call(
                &dispatcher,
                json!({"update": {"start": {
                    "target": {"Library": added.library_id}
                }}}),
            )
            .await;
            assert!(started.ok, "{:?}", started.error);
            let operation_id = started.data.unwrap()["operation_id"].as_str().unwrap().to_owned();
            if policy == Some("ask") {
                // Change the default before waiting for this operation's data.
                // The already-started operation must retain its Ask snapshot.
                let saved = call(
                    &dispatcher,
                    json!({"settings": {"set_update_policy": {"policy": "keep_local"}}}),
                )
                .await;
                assert!(saved.ok, "{:?}", saved.error);
            }
            let mut decided = false;
            loop {
                let state = update_status(&dispatcher, &added.library_id).await;
                assert_eq!(state["operation_id"], operation_id);
                assert_ne!(state["phase"], "Aborted", "{state:?}");
                assert_eq!(state["counts"]["failed"], 0, "{state:?}");
                if state["phase"] == "Reviewing" && policy == Some("ask") {
                    assert!(!decided, "whole-operation choice did not resolve the page");
                    let compared = call(
                        &dispatcher,
                        json!({"update": {"diff": {"target": {"Library": added.library_id}}}}),
                    )
                    .await;
                    assert!(compared.ok, "{:?}", compared.error);
                    let before = compared.data.unwrap();
                    assert_eq!(before["differences"][0]["incoming"]["meta"]["title"], "Ask source");
                    let revision = before["revision"].as_u64().unwrap();
                    let stale = call(
                        &dispatcher,
                        json!({"update": {"decide": {
                            "operation_id": operation_id, "view_revision": revision - 1, "choice": "keep_local"
                        }}}),
                    )
                    .await;
                    assert!(!stale.ok, "expired decision reported success");
                    let unchanged = call(
                        &dispatcher,
                        json!({"update": {"diff": {"target": {"Library": added.library_id}}}}),
                    )
                    .await;
                    assert!(unchanged.ok, "{:?}", unchanged.error);
                    assert_eq!(unchanged.data.unwrap(), before);
                    let accepted = call(
                        &dispatcher,
                        json!({"update": {"decide": {
                            "operation_id": operation_id, "view_revision": revision, "choice": "accept_source"
                        }}}),
                    )
                    .await;
                    assert!(accepted.ok, "{:?}", accepted.error);
                    decided = true;
                }
                if state["phase"] == "Finished" {
                    assert_eq!(decided, policy == Some("ask"));
                    break;
                }
                tokio::task::yield_now().await;
            }
            assert_eq!(
                context
                    .handler
                    .db
                    .get_music_file_detail(&ids[0])
                    .unwrap()
                    .unwrap()
                    .meta
                    .title,
                expected
            );
        }
        // Real protocol failure -> CLI status -> retry only through the existing owner.
        fixture.invalid_listing.store(true, std::sync::atomic::Ordering::SeqCst);
        let started = call(
            &dispatcher,
            json!({"update": {"start": {"target": {"Library": added.library_id}}}}),
        )
        .await;
        assert!(started.ok, "{:?}", started.error);
        let failed = loop {
            let state = update_status(&dispatcher, &added.library_id).await;
            assert_eq!(state["operation_id"], started.data.as_ref().unwrap()["operation_id"]);
            assert_ne!(state["phase"], "Aborted", "{state:?}");
            if state["phase"] == "Finished" {
                break state;
            }
            tokio::task::yield_now().await;
        };
        assert!(failed["counts"]["failed"].as_u64().unwrap() > 0);
        fixture
            .invalid_listing
            .store(false, std::sync::atomic::Ordering::SeqCst);
        let retried = call(
            &dispatcher,
            json!({"update": {"retry": {"operation_id": failed["operation_id"]}}}),
        )
        .await;
        assert!(retried.ok, "{:?}", retried.error);
        let retry_id = retried.data.unwrap()["operation_id"].clone();
        assert_ne!(retry_id, failed["operation_id"]);
        loop {
            let state = update_status(&dispatcher, &added.library_id).await;
            assert_eq!(state["operation_id"], retry_id);
            assert_ne!(state["phase"], "Aborted", "{state:?}");
            if state["phase"] == "Finished" {
                assert_eq!(state["counts"]["failed"], 0);
                assert_eq!(state["enumeration_complete"], true);
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(
            call(
                &dispatcher,
                json!({"settings": {"set_update_policy": {"policy": "ask"}}})
            )
            .await
            .ok
        );
        *fixture.navidrome_title.lock().unwrap() = "Stopped source".into();
        assert!(
            call(
                &dispatcher,
                json!({"update": {"start": {"target": {"Library": added.library_id}}}})
            )
            .await
            .ok
        );
        let reviewing = loop {
            let state = update_status(&dispatcher, &added.library_id).await;
            assert_ne!(state["phase"], "Aborted", "{state:?}");
            if state["phase"] == "Reviewing" {
                break state;
            }
            tokio::task::yield_now().await;
        };
        let stopped = call(
            &dispatcher,
            json!({"update": {"stop": {"operation_id": reviewing["operation_id"]}}}),
        )
        .await;
        assert!(stopped.ok, "{:?}", stopped.error);
        assert_eq!(stopped.data.unwrap()["phase"], "Aborted");
        assert_eq!(
            context
                .handler
                .db
                .get_music_file_detail(&ids[0])
                .unwrap()
                .unwrap()
                .meta
                .title,
            "Ask source"
        );
        assert!(
            call(
                &dispatcher,
                json!({"settings": {"set_update_policy": {"policy": "keep_local"}}})
            )
            .await
            .ok
        );
        stale_catalog_decisions(&context.handler, &added.library_id).await;
        let status = call(&dispatcher, json!({"settings": "status"})).await;
        assert!(status.ok, "{:?}", status.error);
        assert_eq!(status.data.unwrap()["catalog_update_policy"], "keep_local");
        assert!(
            !context
                .handler
                .db
                .external_source_config(&added.library_id)
                .unwrap()
                .unwrap()
                .auto_update
        );
        assert!(
            context
                .handler
                .start_external_catalog_update(&added.library_id, "disabled-background".into(), true, None,)
                .is_err()
        );
    })
    .await;
    drop(dispatcher);
    invoke.await.unwrap();
    context.handler.favorite_sync_runtime.shutdown_catalog_updates().await;
    drop(context);
    playback.shutdown().await.unwrap();
    journey.expect("detached external update must settle");
}

// T2: selecting a source scope, changing its local settings and retiring it
// must cross the real Invoke/Handler/store boundary. Protocol IO is loopback.
#[tokio::test]
async fn cli_release_sources_selected_scope_can_be_shared_and_removed_without_losing_catalog() {
    for kind in [ExternalSourceKind::WebDav, ExternalSourceKind::Navidrome] {
        let fixture = ProtocolFixture::new(kind).await;
        let scope = match kind {
            ExternalSourceKind::WebDav => {
                fixture.dav_nested.store(true, std::sync::atomic::Ordering::SeqCst);
                // Select /music/ while retaining a real child directory inside
                // that scope. dav_nested alone only adds siblings above it.
                let directory = |path: &str| {
                    format!(
                        "<d:response><d:href>{path}</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"
                    )
                };
                let file = "<d:response><d:href>/music/native-one.wav</d:href><d:propstat><d:prop><d:resourcetype/></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>";
                *fixture.dav_pages.lock().unwrap() = Some(std::collections::HashMap::from([
                    (
                        "/music/".into(),
                        format!(
                            "<d:multistatus xmlns:d=\"DAV:\">{}{}{file}</d:multistatus>",
                            directory("/music/"),
                            directory("/music/child/")
                        ),
                    ),
                    (
                        "/music/child/".into(),
                        format!(
                            "<d:multistatus xmlns:d=\"DAV:\">{}</d:multistatus>",
                            directory("/music/child/")
                        ),
                    ),
                ]));
                json!({"kind": "web_dav", "path": "/music/"})
            }
            ExternalSourceKind::Navidrome => json!({"kind": "navidrome", "music_folder_id": "one"}),
        };
        let playback = HermeticPlaybackFixture::spawn().await.unwrap();
        let mut context = Context::new_with_controller("cli-library-scope", playback.controller()).await;
        let (tx, rx) = tokio::sync::mpsc::channel(8);
        let invoke = tokio::spawn(InvokeHandler::run_for_test(rx, Arc::new(context.handler.clone())));
        let dispatcher = CliDispatcher::activated("cli-release-test", InvokeClient::new(tx), CancellationToken::new());
        let saved = call(
            &dispatcher,
            json!({"source": {"add": {"name": "Scoped source", "connection": fixture.connection}}}),
        )
        .await;
        assert!(saved.ok, "save source: {:?}", saved.error);
        let source_id = saved.data.unwrap()["id"].as_str().unwrap().to_owned();
        let added = call(
            &dispatcher,
            json!({"library": {"add_external": {
                "name": "Selected library", "source_id": source_id, "scope": scope, "auto_update": false
            }}}),
        )
        .await;
        assert!(added.ok, "add scoped library: {:?}", added.error);
        let created = added.data.unwrap();
        assert_eq!(created["update_start_failed"], false);
        let library_id = created["library_id"].as_str().unwrap();
        let operation_id = created["update"]["operation_id"].as_str().unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while let Some(message) = context.rx.recv().await {
                if let Emt::CatalogUpdateChanged(view) = message
                    && view.operation_id == operation_id
                {
                    assert_ne!(view.phase, CatalogUpdatePhase::Aborted);
                    if view.phase == CatalogUpdatePhase::Finished {
                        return;
                    }
                }
            }
            panic!("update channel closed before completion");
        })
        .await
        .expect("initial scoped update finishes");

        let config = context.handler.db.external_source_config(library_id).unwrap().unwrap();
        assert!(!config.auto_update);
        match kind {
            ExternalSourceKind::WebDav => {
                assert!(config.connection.server_url.ends_with("/music/"));
                assert!(
                    fixture
                        .requests
                        .lock()
                        .unwrap()
                        .iter()
                        .all(|(_, path, _)| path != "/other/")
                );
            }
            ExternalSourceKind::Navidrome => assert_eq!(config.connection.music_folder_id.as_deref(), Some("one")),
        }
        let catalog_ids = context.handler.db.get_library_music_ids(library_id).unwrap();
        assert!(
            !catalog_ids.is_empty(),
            "selected source must populate the real catalog"
        );
        let bound_source = call(&dispatcher, json!({"source": {"remove": {"source_id": source_id}}})).await;
        assert!(!bound_source.ok, "a bound source cannot be removed");

        let automatic = call(
            &dispatcher,
            json!({"library": {"set_auto_update": {"library_id": library_id, "enabled": true}}}),
        )
        .await;
        assert!(automatic.ok, "save automatic update: {:?}", automatic.error);
        let shared = call(
            &dispatcher,
            json!({"library": {"set_shared": {"library_id": library_id, "enabled": true}}}),
        )
        .await;
        assert!(shared.ok, "share library: {:?}", shared.error);
        let listed = call(
            &dispatcher,
            json!({"library": {"list": {"ids": [library_id], "scope": "root"}}}),
        )
        .await;
        assert!(listed.ok);
        let items = listed.data.unwrap()["items"].clone();
        assert_eq!(items[0]["meta"]["name"], "Selected library");
        assert_eq!(items[0]["private"]["shared"], true);
        assert_eq!(items[0]["private"]["external"]["auto_update"], true);
        assert_eq!(items[0]["private"]["external"]["source_id"], source_id);
        if kind == ExternalSourceKind::WebDav {
            let children = call(
                &dispatcher,
                json!({"library": {"list": {"ids": [], "scope": {"parent": {"parent_id": library_id}}}}}),
            )
            .await;
            assert!(children.ok);
            let children = children.data.unwrap()["items"].as_array().unwrap().clone();
            assert!(!children.is_empty(), "the fixture includes a WebDAV child directory");
            for child in children {
                assert_eq!(child["private"]["external"]["source_id"], source_id);
            }
        }

        let wrong_removal = call(
            &dispatcher,
            json!({"subscription": {"remove": {"library_id": library_id}}}),
        )
        .await;
        assert!(!wrong_removal.ok, "cancel subscription must reject an external library");
        assert!(context.handler.db.external_source_config(library_id).unwrap().is_some());

        let kept = lianyin_share::structs::music_list::MusicList {
            id: "cli-retained-collection".into(),
            kind: lianyin_share::structs::music_list::ListKind::Collection,
            ..Default::default()
        };
        let references = vec![catalog_ids[0].clone()];
        context.handler.db.create_music_list(&kept).unwrap();
        context.handler.db.list_music_append(&kept.id, &references).unwrap();
        let removed = call(&dispatcher, json!({"library": {"remove": {"library_id": library_id}}})).await;
        assert!(removed.ok, "remove library: {:?}", removed.error);
        assert!(
            context
                .handler
                .db
                .get_list_library(
                    Some(vec![library_id.to_owned()]),
                    &lianyin_share::structs::invoke::ParentFilter::Any,
                )
                .unwrap()
                .is_empty()
        );
        for music_id in catalog_ids {
            assert!(context.handler.db.get_music_file_detail(&music_id).unwrap().is_some());
        }
        assert_eq!(context.handler.db.get_list_music_ids(&kept.id).unwrap(), references);
        let removed_source = call(&dispatcher, json!({"source": {"remove": {"source_id": source_id}}})).await;
        assert!(
            removed_source.ok,
            "retired source can be removed: {:?}",
            removed_source.error
        );
        drop(dispatcher);
        invoke.await.unwrap();
        context.handler.favorite_sync_runtime.shutdown_catalog_updates().await;
        drop(context);
        playback.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn cli_release_sources_local_scan_settings_persist_without_changing_sharing() {
    // Match the library-path fixture convention: production rejects /tmp,
    // while target stays outside watched source and holds no user library.
    let fixture_parent = lianyin_share::development_workspace_root()
        .expect("library tests run in the source workspace")
        .join("target/library-path-test-fixtures");
    std::fs::create_dir_all(&fixture_parent).unwrap();
    let folder = tempfile::Builder::new()
        .prefix("cli-local-add-")
        .tempdir_in(&fixture_parent)
        .unwrap();
    let playback = HermeticPlaybackFixture::spawn().await.unwrap();
    let context = Context::new_with_controller("cli-local-settings", playback.controller()).await;
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    let invoke = tokio::spawn(InvokeHandler::run_for_test(rx, Arc::new(context.handler.clone())));
    let dispatcher = CliDispatcher::activated("cli-release-test", InvokeClient::new(tx), CancellationToken::new());
    let added = call(
        &dispatcher,
        json!({"library": {"add": {"path": folder.path(), "network_mount":true}}}),
    )
    .await;
    assert!(added.ok, "create local root: {:?}", added.error);
    let added = added.data.unwrap();
    let library_id = added["library_id"]
        .as_str()
        .expect("created library must be recoverable");
    assert_eq!(
        added["initial_scan"], "Started",
        "creation is distinct from scan submission"
    );
    assert_eq!(added["scan"]["kind"], "local");
    let activity_id = added["scan"]["activity_id"].as_str().expect("initial scan receipt");
    let status = call(
        &dispatcher,
        json!({"library": {"scan_status": {"library_id": library_id}}}),
    )
    .await;
    assert!(status.ok, "scan status: {:?}", status.error);
    assert_eq!(status.data.unwrap()["activity"]["activity_id"], activity_id);
    let stored = context
        .handler
        .db
        .get_list_library(
            Some(vec![library_id.to_owned()]),
            &lianyin_share::structs::invoke::ParentFilter::Root,
        )
        .unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(
        std::path::Path::new(&stored[0].meta.path),
        dunce::canonicalize(folder.path()).unwrap()
    );
    let changed = call(
        &dispatcher,
        json!({"library": {"set_scan_policy": {
            "library_id": library_id, "auto_watch": false
        }}}),
    )
    .await;
    assert!(changed.ok, "save local root policy: {:?}", changed.error);
    let wrong_removal = call(
        &dispatcher,
        json!({"subscription": {"remove": {"library_id": library_id}}}),
    )
    .await;
    assert!(!wrong_removal.ok, "cancel subscription must reject a local library");
    let listed = call(
        &dispatcher,
        json!({"library": {"list": {"ids": [library_id], "scope": "root"}}}),
    )
    .await;
    assert!(listed.ok);
    let library = &listed.data.as_ref().unwrap()["items"][0];
    assert_eq!(library["private"]["scan_policy"]["network_mount"], true);
    assert_eq!(library["private"]["scan_policy"]["basic_mode"], true);
    assert_eq!(library["private"]["scan_policy"]["auto_watch"], false);
    assert_eq!(library["private"]["shared"], false);
    // Observe both automatic and explicit submissions through the same root ID.
    // Only an empty synthetic directory is scanned; no scraper/network runs.
    let mut expected_activity = None;
    for initial in [true, false] {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let response = call(&dispatcher, json!({"library": {"scan_status": {"limit": 1}}})).await;
                assert!(response.ok, "observe local scan: {:?}", response.error);
                let page = response.data.unwrap();
                let items = page["items"].as_array().unwrap();
                assert_eq!(items.len(), 1);
                assert_eq!(items[0]["root_library_id"], library_id);
                if items[0]["is_busy"] == false {
                    assert_eq!(items[0]["failed_count"], 0);
                    let detail = call(
                        &dispatcher,
                        json!({"library": {"scan_status": {"library_id": library_id}}}),
                    )
                    .await;
                    assert!(detail.ok, "query the exact root: {:?}", detail.error);
                    let detail = detail.data.unwrap();
                    assert_eq!(detail["snapshot"]["root_library_id"], library_id);
                    assert!(
                        detail["activity"].is_object(),
                        "accepted local scan must retain its activity"
                    );
                    if detail["activity"]["phase"] == "Finished" {
                        if let Some(expected) = &expected_activity {
                            assert_eq!(&detail["activity"]["activity_id"], expected);
                        }
                        assert_eq!(detail["activity"]["scan_failure"], Value::Null);
                        assert_eq!(detail["activity"]["result"]["total_count"], 0);
                        break;
                    }
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("empty local scan settles");
        if initial {
            let scan = call(&dispatcher, json!({"library": {"scan": {"library_id": library_id}}})).await;
            assert!(scan.ok, "resubmit local scan: {:?}", scan.error);
            let submitted = scan.data.unwrap();
            assert_eq!(submitted["accepted"], true);
            assert_eq!(submitted["library_id"], library_id);
            assert_eq!(submitted["scan"]["kind"], "local");
            assert!(
                submitted["scan"]["activity_id"]
                    .as_str()
                    .is_some_and(|id| !id.is_empty()),
                "submission must identify the scan, not just a reusable target"
            );
            expected_activity = Some(submitted["scan"]["activity_id"].clone());
        }
    }
    let removed = call(&dispatcher, json!({"library": {"remove": {"library_id": library_id}}})).await;
    assert!(removed.ok, "remove settled root: {:?}", removed.error);
    assert!(context.handler.scrape_scheduler.root_activity(library_id).is_none());
    let gone = call(
        &dispatcher,
        json!({"library": {"scan_status": {"library_id": library_id}}}),
    )
    .await;
    assert!(!gone.ok, "removed target is not an idle successful scan");

    // Adding an ordinary folder must publish its local default before first playback.
    let local = tempfile::tempdir_in(&fixture_parent).unwrap();
    let db = &context.handler.db;
    db.set_audio_retention(lianyin_share::structs::settings::AudioRetention::Save)
        .unwrap();
    let added = call(&dispatcher, json!({"library": {"add": {"path":local.path()}}})).await;
    assert!(added.ok, "add local folder: {:?}", added.error);
    let local_id = added.data.as_ref().unwrap()["library_id"].as_str().unwrap();
    let sender = db.complete_copy_sender();
    assert!(sender.policy_for(Some(local_id)).is_none());
    db.set_audio_retention(lianyin_share::structs::settings::AudioRetention::Cache)
        .unwrap();
    assert!(sender.policy_for(Some(local_id)).is_none());
    drop(dispatcher);
    invoke.await.unwrap();
    drop(context);
    playback.shutdown().await.unwrap();
}

#[tokio::test]
async fn cli_release_sources_connections_manage_auth_before_library_creation() {
    for kind in [ExternalSourceKind::WebDav, ExternalSourceKind::Navidrome] {
        let fixture = ProtocolFixture::new(kind).await;
        let playback = HermeticPlaybackFixture::spawn()
            .await
            .expect("device-free playback dependency");
        let context = Context::new_with_controller("cli-connections", playback.controller()).await;
        let (tx, rx) = tokio::sync::mpsc::channel(8);
        let invoke = tokio::spawn(InvokeHandler::run_for_test(rx, Arc::new(context.handler.clone())));
        let dispatcher = CliDispatcher::activated("cli-release-test", InvokeClient::new(tx), CancellationToken::new());

        let checked = call(
            &dispatcher,
            json!({"source": {"check": {"connection": fixture.connection}}}),
        )
        .await;
        assert!(checked.ok, "connection check: {:?}", checked.error);
        let saved = call(
            &dispatcher,
            json!({"source": {"add": {"name": "Test source", "connection": fixture.connection}}}),
        )
        .await;
        assert!(saved.ok, "save connection: {:?}", saved.error);
        let summary = saved.data.expect("public source summary");
        let source_id = summary["id"].as_str().expect("source id");
        assert_eq!(summary["name"], "Test source");
        assert!(summary.get("password").is_none());
        assert!(summary.get("username").is_none());
        let browsed = call(
            &dispatcher,
            json!({"source": {"browse": {"source_id": source_id, "path": null}}}),
        )
        .await;
        assert!(browsed.ok, "browse saved connection: {:?}", browsed.error);
        assert!(browsed.data.expect("browse scope")["entries"].is_array());

        // An expired saved password must be replaceable without first building a
        // library. Seed that precondition through the actual connection owner.
        let mut expired = fixture.connection.clone();
        expired.password = "expired-fixture-password".into();
        context
            .handler
            .db
            .save_external_connection(
                source_id,
                ExternalSourceProfile {
                    name: "Test source".into(),
                    connection: expired,
                },
            )
            .expect("expired connection");
        let rejected = call(
            &dispatcher,
            json!({"source": {"update_auth": {"source_id": source_id, "password": "invalid-fixture-password"}}}),
        )
        .await;
        assert!(!rejected.ok, "invalid credentials must not be saved");
        assert_eq!(
            context
                .handler
                .db
                .external_connection(source_id)
                .unwrap()
                .connection
                .password,
            "expired-fixture-password"
        );
        let updated = call(
            &dispatcher,
            json!({"source": {"update_auth": {"source_id": source_id, "password": fixture.connection.password}}}),
        )
        .await;
        assert!(updated.ok, "update unbound connection: {:?}", updated.error);
        assert_eq!(
            context
                .handler
                .db
                .external_connection(source_id)
                .unwrap()
                .connection
                .password,
            fixture.connection.password
        );

        let listed = call(&dispatcher, json!({"source": {"list": {}}})).await;
        assert!(listed.ok);
        let public = listed.data.expect("source list");
        assert_eq!(public["items"].as_array().unwrap().len(), 1);
        assert!(!public.to_string().contains(&fixture.connection.password));
        let removed = call(&dispatcher, json!({"source": {"remove": {"source_id": source_id}}})).await;
        assert!(removed.ok, "remove unbound source: {:?}", removed.error);
        assert!(context.handler.db.saved_external_sources().unwrap().is_empty());

        drop(dispatcher);
        invoke.await.expect("Invoke ingress joined");
        drop(context);
        playback.shutdown().await.expect("join playback fixture");
    }
}

// T2: local Invoke search must constrain membership before ranking/pagination,
// while the remote search request remains the existing protocol.
#[tokio::test]
async fn cli_release_queries_search_scopes_before_paging_and_counting() {
    use lianyin_share::structs::music::{Music, MusicId};

    let folder = tempfile::tempdir().unwrap();
    let playback = HermeticPlaybackFixture::spawn().await.unwrap();
    let context = Context::new_with_controller("cli-query-scope", playback.controller()).await;
    let db = &context.handler.db;
    let mut selected = Vec::new();
    for (library_id, titles) in [
        ("elsewhere", vec!["Querytrack"]),
        ("selected", vec!["Querytrack Alpha", "Querytrack Beta"]),
    ] {
        let path = folder.path().join(library_id);
        std::fs::create_dir(&path).unwrap();
        db.create_library(&Library::new(library_id.into(), &path).unwrap())
            .unwrap();
        for title in titles {
            let mut music = Music::default();
            music.meta.id = MusicId::new();
            music.meta.title = title.into();
            music.private.library_id = Some(library_id.into());
            music.private.local_path = path.join(format!("{title}.flac")).to_string_lossy().into_owned();
            if library_id == "selected" {
                selected.push(music.meta.id.clone());
            }
            db.batch_insert_music(vec![music]).unwrap();
        }
    }
    for mode in ["Fuzzy", "Exact"] {
        let mut found = Vec::new();
        for offset in 0..2 {
            let request = serde_json::from_value(json!({
                "keyword": "Querytrack", "library_id": "selected",
                "offset": offset, "limit": 1, "match_mode": mode
            }))
            .unwrap();
            let page = context.handler.search_musics(request).await.unwrap();
            assert_eq!(page.total, 2, "{mode} total belongs to the selected library");
            assert_eq!(page.items.len(), 1);
            assert_eq!(page.has_more, offset == 0);
            found.push(page.items[0].id.clone());
        }
        found.sort();
        selected.sort();
        assert_eq!(found, selected, "{mode} pages contain only selected members");
    }
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    let invoke = tokio::spawn(InvokeHandler::run_for_test(rx, Arc::new(context.handler.clone())));
    let dispatcher = CliDispatcher::activated("cli-release-test", InvokeClient::new(tx), CancellationToken::new());
    let page = call(
        &dispatcher,
        json!({"library": {"search": {
            "keyword": "Querytrack", "library_id": "selected", "offset": 0, "limit": 1
        }}}),
    )
    .await;
    assert!(page.ok, "scoped CLI search: {:?}", page.error);
    assert_eq!(page.data.unwrap()["total"], 2);
    let first = call(
        &dispatcher,
        json!({"library": {"tracks": {
            "library_id": "selected", "limit": 1, "cursor": null
        }}}),
    )
    .await;
    assert!(first.ok, "CLI library page: {:?}", first.error);
    let first = first.data.unwrap();
    assert_eq!(first["library_id"], "selected");
    assert_eq!(first["has_more"], true);
    let second = call(
        &dispatcher,
        json!({"library": {"tracks": {
            "library_id": "selected", "limit": 1, "cursor": first["next_cursor"]
        }}}),
    )
    .await;
    assert!(second.ok);
    let second = second.data.unwrap();
    assert_eq!(second["has_more"], false);
    assert_ne!(first["items"][0]["id"], second["items"][0]["id"]);
    drop(dispatcher);
    invoke.await.unwrap();
    drop(context);
    playback.shutdown().await.unwrap();
}

// T2: byte-limited CLI pages must preserve the actual SQL keyset cursor and
// search offsets. In-memory page tests cannot prove no records are skipped.
#[tokio::test]
async fn cli_release_pages_keep_music_cursors_and_search_offsets_under_byte_budget() {
    use lianyin_share::structs::music::{Music, MusicId};
    let folder = tempfile::tempdir().unwrap();
    let playback = HermeticPlaybackFixture::spawn().await.unwrap();
    let context = Context::new_with_controller("cli-page-budget", playback.controller()).await;
    context
        .handler
        .db
        .create_library(&Library::new("paged".into(), folder.path()).unwrap())
        .unwrap();
    let album = "曲\"".repeat(4_000);
    let mut expected = Vec::new();
    for index in 0..4 {
        let mut music = Music::default();
        music.meta.id = MusicId::new();
        expected.push(music.meta.id.clone());
        music.meta.title = format!("Budgettrack {index}");
        music.meta.album = album.clone();
        music.private.library_id = Some("paged".into());
        music.private.local_path = folder
            .path()
            .join(format!("{index}.flac"))
            .to_string_lossy()
            .into_owned();
        context.handler.db.batch_insert_music(vec![music]).unwrap();
    }
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    let invoke = tokio::spawn(InvokeHandler::run_for_test(rx, Arc::new(context.handler.clone())));
    let dispatcher = CliDispatcher::activated("cli-release-test", InvokeClient::new(tx), CancellationToken::new());
    for search in [false, true] {
        let mut cursor = Value::Null;
        let mut offset = 0;
        let mut found = Vec::new();
        for _ in 0..4 {
            let command = if search {
                json!({"library": {"search": {"library_id": "paged", "keyword": "Budgettrack", "offset": offset, "limit": 4}}})
            } else {
                json!({"library": {"tracks": {"library_id": "paged", "cursor": cursor, "limit": 4}}})
            };
            let response = call(&dispatcher, command).await;
            assert!(response.ok, "{:?}", response.error);
            assert!(
                serde_json::to_vec(&response).unwrap().len() <= 65_536,
                "the entire CLI envelope must fit"
            );
            let data = response.data.unwrap();
            let items = data["items"].as_array().unwrap();
            assert!(!items.is_empty());
            for item in items {
                assert_eq!(item["album"], album, "a page cannot truncate catalog fields");
                found.push(serde_json::from_value::<MusicId>(item["id"].clone()).unwrap());
            }
            offset += items.len();
            if data["has_more"] == false {
                break;
            }
            if search {
                assert_eq!(data["next_offset"], offset, "advance by the number actually returned");
            } else {
                cursor = data["next_cursor"].clone();
                assert!(!cursor.is_null());
            }
        }
        expected.sort();
        found.sort();
        assert_eq!(
            found, expected,
            "byte-limited pages must neither skip nor repeat tracks"
        );
    }
    let mut large = Music::default();
    large.meta.id = MusicId::new();
    large.meta.title = "Oversizedtrack".into();
    large.meta.album = "曲".repeat(65_536);
    large.private.library_id = Some("paged".into());
    large.private.local_path = folder.path().join("large.flac").to_string_lossy().into_owned();
    context.handler.db.batch_insert_music(vec![large]).unwrap();
    let response = call(
        &dispatcher,
        json!({"library": {"search": {"library_id": "paged", "keyword": "Oversizedtrack", "offset": 0, "limit": 4}}}),
    )
    .await;
    assert!(
        !response.ok,
        "an oversized single item must not be returned or silently truncated"
    );
    assert_eq!(
        serde_json::to_value(response.error.unwrap().code).unwrap(),
        "response_too_large"
    );
    drop(dispatcher);
    invoke.await.unwrap();
    drop(context);
    playback.shutdown().await.unwrap();
}

// T2: the CLI scope, generated queries, per-library settings and scan snapshots
// must agree on the same page. A projection-only test cannot prove that handoff.
#[tokio::test]
async fn cli_release_library_pages_preserve_tree_scope_and_scan_continuation() {
    let folder = tempfile::tempdir().unwrap();
    let playback = HermeticPlaybackFixture::spawn().await.unwrap();
    let context = Context::new_with_controller("cli-library-pages", playback.controller()).await;
    for (id, parent) in [
        ("root-c", None),
        ("root-a", None),
        ("root-b", None),
        ("child-b", Some("root-a")),
        ("child-a", Some("root-a")),
        ("grandchild", Some("child-a")),
    ] {
        let mut library = Library::new(id.into(), &folder.path().join(id)).unwrap();
        library.meta.name = if id == "root-c" { "Ahead" } else { "Same name" }.into();
        library.parent_id = parent.map(str::to_owned);
        context.handler.db.create_library(&library).unwrap();
    }
    context
        .handler
        .db
        .set_library_scan_policy(&lianyin_share::structs::invoke::SetLibraryScanPolicyInvoke {
            library_id: "root-b".to_string(),
            basic_mode: Some(true),
            auto_watch: Some(false),
            ..Default::default()
        })
        .unwrap();
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    let invoke = tokio::spawn(InvokeHandler::run_for_test(rx, Arc::new(context.handler.clone())));
    let dispatcher = CliDispatcher::activated("cli-release-test", InvokeClient::new(tx), CancellationToken::new());
    for (scope, expected) in [
        (json!("root"), vec!["root-c", "root-a", "root-b"]),
        (json!({"parent": {"parent_id": "root-a"}}), vec!["child-a", "child-b"]),
    ] {
        let mut cursor = Value::Null;
        let mut found = Vec::new();
        for _ in 0..expected.len() {
            let response = call(
                &dispatcher,
                json!({"library": {"list": {
                    "ids": [], "scope": scope, "cursor": cursor, "limit": 1
                }}}),
            )
            .await;
            assert!(response.ok, "{:?}", response.error);
            let page = response.data.unwrap();
            let items = page["items"].as_array().unwrap();
            assert_eq!(items.len(), 1, "the query must return only this page's libraries");
            let item = &items[0];
            found.push(item["meta"]["id"].as_str().unwrap().to_owned());
            if item["meta"]["id"] == "root-b" {
                assert_eq!(item["private"]["scan_policy"]["basic_mode"], true);
                assert_eq!(item["private"]["scan_policy"]["auto_watch"], false);
            }
            cursor = page["next_cursor"].clone();
            if page["has_more"] == false {
                assert!(cursor.is_null());
                break;
            }
            assert!(!cursor.is_null());
        }
        assert_eq!(
            found, expected,
            "scope and equal-name ordering must survive continuation"
        );
    }
    // Explicit IDs retain their existing meaning even when a parent filter is supplied.
    let selected = call(
        &dispatcher,
        json!({"library": {"list": {
            "ids": ["child-b"], "scope": "root", "cursor": null, "limit": 1
        }}}),
    )
    .await
    .data
    .unwrap();
    assert_eq!(selected["items"][0]["meta"]["id"], "child-b");
    assert_eq!(selected["has_more"], false);
    let mut cursor = Value::Null;
    let mut roots = Vec::new();
    for _ in 0..3 {
        let response = call(
            &dispatcher,
            json!({"library": {"scan_status": {
                "cursor": cursor, "limit": 1
            }}}),
        )
        .await;
        assert!(response.ok, "{:?}", response.error);
        let page = response.data.unwrap();
        let items = page["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        roots.push(items[0]["root_library_id"].as_str().unwrap().to_owned());
        assert_eq!(items[0]["is_busy"], false);
        cursor = page["next_cursor"].clone();
        if page["has_more"] == false {
            assert!(cursor.is_null());
            break;
        }
        assert!(!cursor.is_null());
    }
    assert_eq!(roots, vec!["root-c", "root-a", "root-b"]);

    // Seed only the directory observations through AppDb. This query journey
    // needs no HTTP server; protocol parsing is covered by the WebDAV journey.
    use crate::external_source::{ExternalSourceConfig, webdav::DavDirectory};
    use lianyin_share::structs::external_source::ExternalSourceConnection;
    let dav = Library::new("dav".into(), &folder.path().join("dav")).unwrap();
    context
        .handler
        .db
        .create_external_library(
            &dav,
            ExternalSourceConfig {
                connection: ExternalSourceConnection {
                    kind: ExternalSourceKind::WebDav,
                    server_url: "https://dav.invalid/".into(),
                    username: "fixture".into(),
                    password: "fixture".into(),
                    music_folder_id: None,
                },
                auto_update: false,
            },
        )
        .unwrap();
    let revision = context.handler.db.external_root_revision("dav").unwrap().unwrap();
    let cancelled = CancellationToken::new();
    for (parent, directories) in [
        ("/", vec!["/A/", "/B/", "/C/"]),
        ("/B/", vec!["/B/Deep/"]),
        ("/", vec!["/A/", "/C/"]),
    ] {
        context
            .handler
            .db
            .observe_external_directory(
                "dav",
                revision,
                parent,
                &DavDirectory {
                    is_directory: true,
                    files: vec![],
                    directories: directories.into_iter().map(str::to_owned).collect(),
                    partial: false,
                    failed_hrefs: vec![],
                },
                &cancelled,
            )
            .unwrap();
    }
    let mut cursor = Value::Null;
    let mut names = Vec::new();
    for _ in 0..2 {
        let response = call(
            &dispatcher,
            json!({"library": {"list": {
                "ids": [], "scope": {"parent": {"parent_id": "dav"}}, "cursor": cursor, "limit": 1
            }}}),
        )
        .await;
        assert!(response.ok, "{:?}", response.error);
        let page = response.data.unwrap();
        assert_eq!(page["items"].as_array().unwrap().len(), 1);
        names.push(page["items"][0]["meta"]["name"].as_str().unwrap().to_owned());
        cursor = page["next_cursor"].clone();
        if page["has_more"] == false {
            assert!(cursor.is_null());
            break;
        }
        assert!(!cursor.is_null());
    }
    assert_eq!(
        names,
        vec!["A", "C"],
        "missing B must not enter any current-library page"
    );
    use lianyin_share::structs::invoke::ParentFilter;
    let missing = context
        .handler
        .db
        .get_list_library(None, &ParentFilter::ChildOf("dav".into()))
        .unwrap()
        .into_iter()
        .find(|library| library.meta.name == "B")
        .unwrap();
    let descendants = context
        .handler
        .db
        .get_list_library(None, &ParentFilter::ChildOf(missing.meta.id.clone()))
        .unwrap();
    assert_eq!(descendants.len(), 1, "hidden descendants remain stored");
    assert_eq!(descendants[0].meta.name, "Deep");
    for (ids, parent_filter, scope) in [
        (
            None,
            ParentFilter::ChildOf(missing.meta.id.clone()),
            json!({"parent": {"parent_id": missing.meta.id}}),
        ),
        (
            Some(vec![descendants[0].meta.id.clone()]),
            ParentFilter::Root,
            json!("root"),
        ),
    ] {
        assert!(
            context
                .handler
                .db
                .get_current_list_library(ids.clone(), &parent_filter)
                .unwrap()
                .is_empty(),
            "existing scoped reads must keep missing descendants hidden"
        );
        let response = call(
            &dispatcher,
            json!({"library": {"list": {
                "ids": ids.unwrap_or_default(), "scope": scope, "limit": 1
            }}}),
        )
        .await;
        assert!(response.ok, "{:?}", response.error);
        assert_eq!(response.data.unwrap()["items"], json!([]));
    }
    drop(dispatcher);
    invoke.await.unwrap();
    drop(context);
    playback.shutdown().await.unwrap();
}
