//! T1: real CLI dispatch with one generated Invoke reply boundary. Cross-peer
//! outcomes and budget paging are projections; real H3 subscription is covered separately.
use lianyin_share::structs::{
    emit::RemoteEndpointContent,
    invoke::{Ivk, RemoteBrowseReadFailure},
    library::Library,
};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tokio_util::sync::CancellationToken;

use crate::cli::{
    contract::{CLI_SCHEMA_VERSION, CliErrorCode, CliRequest},
    dispatcher::CliDispatcher,
    invoke_client::InvokeClient,
};

#[tokio::test]
async fn cli_release_subscription_pages_keep_peer_outcomes_under_budget() {
    let (tx, mut rx) = tokio::sync::mpsc::channel(2);
    let all_failed = Arc::new(AtomicBool::new(false));
    let reply_all_failed = all_failed.clone();
    let backend = tokio::spawn(async move {
        while let Some(invoke) = rx.recv().await {
            let Ivk::GetRemoteSharedLibraries(reply, params) = invoke else {
                panic!("expected shared root browse");
            };
            assert!(params.endpoint_id.is_none());
            if reply_all_failed.load(Ordering::SeqCst) {
                reply
                    .send(Ok(vec![
                        RemoteEndpointContent {
                            endpoint_id: "peer-offline".into(),
                            display_name: "Offline".into(),
                            items: Err(RemoteBrowseReadFailure::Unavailable),
                        },
                        RemoteEndpointContent {
                            endpoint_id: "peer-denied".into(),
                            display_name: "Restricted".into(),
                            items: Err(RemoteBrowseReadFailure::AccessDenied),
                        },
                    ]))
                    .unwrap();
                continue;
            }
            let mut sources = Vec::new();
            for (endpoint, display_name) in [("peer-b", "Device B"), ("peer-a", "Device A")] {
                let libraries = ["shared", "extra"].map(|id| {
                    let mut library = Library::empty(id.into());
                    library.meta.name = "x".repeat(18_000);
                    library
                });
                sources.push(RemoteEndpointContent {
                    endpoint_id: endpoint.into(),
                    display_name: display_name.into(),
                    items: Ok(libraries.into()),
                });
            }
            sources.extend([
                RemoteEndpointContent {
                    endpoint_id: "peer-empty".into(),
                    display_name: "Empty".into(),
                    items: Ok(vec![]),
                },
                RemoteEndpointContent {
                    endpoint_id: "peer-offline".into(),
                    display_name: "Offline".into(),
                    items: Err(RemoteBrowseReadFailure::Unavailable),
                },
                RemoteEndpointContent {
                    endpoint_id: "peer-denied".into(),
                    display_name: "Restricted".into(),
                    items: Err(RemoteBrowseReadFailure::AccessDenied),
                },
            ]);
            reply.send(Ok(sources)).unwrap();
        }
    });
    let dispatcher = CliDispatcher::activated("subscription-pages", InvokeClient::new(tx), CancellationToken::new());
    let mut cursor = Value::Null;
    let mut outcomes = Vec::new();
    let mut finished = false;
    for _ in 0..4 {
        let response = dispatcher
            .dispatch(CliRequest {
                schema_version: CLI_SCHEMA_VERSION,
                profile_hash: "subscription-pages".into(),
                request_id: uuid::Uuid::now_v7().to_string(),
                command: serde_json::from_value(json!({"subscription": {"browse": {
                    "endpoint_id": null, "parent_id": null, "cursor": cursor, "limit": 50
                }}}))
                .unwrap(),
            })
            .await;
        assert!(response.ok, "{:?}", response.error);
        assert!(
            serde_json::to_vec(&response).unwrap().len() <= 65_536,
            "whole subscription page must fit"
        );
        let page = response.data.unwrap();
        assert_eq!(
            page["partial"], true,
            "partial describes all read outcomes, not only this page"
        );
        for item in page["items"].as_array().unwrap() {
            let endpoint = item["endpoint_id"].as_str().unwrap();
            let detail = match item["status"].as_str().unwrap() {
                "library" => {
                    assert_eq!(item["library"]["meta"]["name"], "x".repeat(18_000));
                    assert_eq!(
                        item["display_name"],
                        if endpoint == "peer-a" { "Device A" } else { "Device B" }
                    );
                    item["library"]["meta"]["id"].as_str().unwrap().to_owned()
                }
                "empty" => {
                    assert_eq!(item["display_name"], "Empty");
                    "empty".into()
                }
                "failed" => {
                    assert_eq!(
                        item["display_name"],
                        if endpoint == "peer-offline" {
                            "Offline"
                        } else {
                            "Restricted"
                        }
                    );
                    item["error"].as_str().unwrap().to_owned()
                }
                status => panic!("unexpected outcome {status}"),
            };
            outcomes.push((endpoint.to_owned(), detail));
        }
        let next = page["next_cursor"].clone();
        if page["has_more"] == false {
            assert!(next.is_null());
            finished = true;
            break;
        }
        assert!(next.is_string());
        assert_ne!(next, cursor, "continuation must advance");
        cursor = next;
    }
    assert!(finished, "all outcomes must reach a terminal page");
    assert_eq!(
        outcomes,
        [
            ("peer-a", "extra"),
            ("peer-a", "shared"),
            ("peer-b", "extra"),
            ("peer-b", "shared"),
            ("peer-denied", "AccessDenied"),
            ("peer-empty", "empty"),
            ("peer-offline", "Unavailable"),
        ]
        .map(|(endpoint, detail)| (endpoint.to_owned(), detail.to_owned()))
    );
    all_failed.store(true, Ordering::SeqCst);
    let failed = dispatcher
        .dispatch(CliRequest {
            schema_version: CLI_SCHEMA_VERSION,
            profile_hash: "subscription-pages".into(),
            request_id: uuid::Uuid::now_v7().to_string(),
            command: serde_json::from_value(json!({"subscription": {"browse": {
                "endpoint_id": null, "parent_id": null, "limit": 1
            }}}))
            .unwrap(),
        })
        .await;
    assert!(!failed.ok);
    assert!(failed.data.is_none(), "all peers failed before selecting a page");
    assert_eq!(failed.error.unwrap().code, CliErrorCode::BackendError);
    drop(dispatcher);
    backend.await.unwrap();
}
