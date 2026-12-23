//! T2: a synthetic loopback DAV server drives the real Handler, parser, catalog
//! operation and public queries. Storage-only tests cannot prove those handoffs.
use super::remove_library_tests::Context;
use crate::external_source::tests::ProtocolFixture;
use lianyin_share::structs::{
    catalog_metadata::{CatalogUpdatePhase, CatalogUpdateTarget, CatalogUpdateView},
    emit::Emt,
    external_source::*,
    invoke::*,
    library::Library,
    music::MusicId,
    music_list::{SortField, SortOrder},
};
use std::{collections::HashMap, sync::atomic::Ordering, time::Duration};

fn page(parent: &str, directories: &[&str], files: &[&str], failure: &str) -> String {
    let collection = |href: &str| {
        format!(
            "<d:response><d:href>{href}</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"
        )
    };
    let mut body = collection(parent);
    for directory in directories {
        body.push_str(&collection(directory));
    }
    for file in files {
        body.push_str(&format!("<d:response><d:href>{file}</d:href><d:propstat><d:prop><d:resourcetype/></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"));
    }
    format!(r#"<d:multistatus xmlns:d="DAV:">{body}{failure}</d:multistatus>"#)
}

fn full_tree() -> HashMap<String, String> {
    HashMap::from([
        ("/".into(), page("/", &["/Album%20One/", "/Empty/"], &["/root.wav"], "")),
        ("/Empty/".into(), page("/Empty/", &[], &[], "")),
        (
            "/Album%20One/".into(),
            page(
                "/Album%20One/",
                &["/Album%20One/Disc/"],
                &["/Album%20One/child.wav"],
                "",
            ),
        ),
        (
            "/Album%20One/Disc/".into(),
            page("/Album%20One/Disc/", &[], &["/Album%20One/Disc/deep.wav"], ""),
        ),
    ])
}

async fn finished(context: &mut Context, operation: &str) -> CatalogUpdateView {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(Emt::CatalogUpdateChanged(view)) = context.rx.recv().await {
                if view.operation_id == operation
                    && matches!(view.phase, CatalogUpdatePhase::Finished | CatalogUpdatePhase::Aborted)
                {
                    return view;
                }
            }
        }
    })
    .await
    .expect("catalog operation must settle")
}

async fn scan(context: &mut Context, root: &str) -> CatalogUpdateView {
    let view = context
        .handler
        .start_catalog_update(StartCatalogUpdateInvoke {
            target: CatalogUpdateTarget::Library(root.to_owned()),
            request_id: uuid::Uuid::now_v7().to_string(),
        })
        .await
        .unwrap();
    finished(context, &view.operation_id).await
}

async fn children(context: &Context, parent: &str) -> Vec<Library> {
    context
        .handler
        .get_library(GetLibraryInvoke {
            ids: None,
            parent_filter: ParentFilter::ChildOf(parent.to_owned()),
        })
        .await
        .unwrap()
}

fn ids(context: &Context, library: &str, recursive: bool) -> Vec<MusicId> {
    context
        .handler
        .db
        .query_ordered_music_ids_for_library_scope(library, recursive, &SortField::Title, &SortOrder::Asc, false)
        .unwrap()
}

#[cfg(not(feature = "local-preview"))]
include!("private_tests/webdav_tree_tests.rs");

#[tokio::test]
async fn webdav_long_selected_directory_scans_and_reads_after_reopen() {
    // T2: the saved connection is short, but selecting the listed scope makes
    // its request URL longer. Scan and playback must agree on the saved href.
    let mut context = Context::new("long-webdav-scope").await;
    let service = ProtocolFixture::new(ExternalSourceKind::WebDav).await;
    let segment = "每日推荐".repeat(8);
    let encoded_segment = "%E6%AF%8F%E6%97%A5%E6%8E%A8%E8%8D%90".repeat(8);
    let label = format!("{segment}\u{a0}100%");
    let scope = format!("/{encoded_segment}%C2%A0100%25/");
    let track = format!("{scope}track.wav");
    *service.dav_pages.lock().unwrap() = Some(HashMap::from([
        ("/".into(), page("/", &[&scope, "/other/"], &["/outside.wav"], "")),
        (scope.clone(), page(&scope, &[], &[&track], "")),
    ]));
    let source = context
        .handler
        .save_external_source(SaveExternalSourceInvoke {
            name: "Test DAV".into(),
            connection: service.connection.clone(),
        })
        .await
        .unwrap();
    let page = context
        .handler
        .browse_external_source(BrowseExternalSourceInvoke {
            source_id: source.id.clone(),
            path: None,
        })
        .await
        .unwrap();
    let selected = page.entries.into_iter().find(|entry| entry.name == label).unwrap();
    let added = context
        .handler
        .add_external_library(AddExternalLibraryInvoke {
            name: String::new(),
            source_id: source.id,
            scope: ExternalLibraryScope::WebDav { path: selected.id },
            auto_update: false,
        })
        .await
        .expect("a long, listed collection can be selected and bound");
    let initial = finished(&mut context, &added.update.unwrap().operation_id).await;
    assert_eq!(initial.phase, CatalogUpdatePhase::Finished);
    assert!(initial.enumeration_complete);
    assert_eq!(initial.counts.failed, 0);
    let mut context = context.reopen().await;
    let update = scan(&mut context, &added.library_id).await;
    assert_eq!(update.phase, CatalogUpdatePhase::Finished);
    assert!(update.enumeration_complete);
    assert_eq!(update.counts.failed, 0);

    let db = &context.handler.db;
    let instance = db
        .external_instance_for_native(&added.library_id, &track)
        .unwrap()
        .unwrap();
    let music = db.external_resource(instance).unwrap().unwrap().music_id;
    assert_eq!(
        db.get_library_music_ids(&added.library_id).unwrap(),
        vec![music.clone()]
    );
    let target = crate::resource_reader::open_external_resource(db, &music, &Default::default())
        .await
        .unwrap()
        .unwrap();
    let bytes = target.range(db, 4, 11).await.unwrap().bytes().await.unwrap();
    assert_eq!(bytes.as_ref(), &service.bytes[4..12]);
    assert!(
        service
            .ranges
            .lock()
            .unwrap()
            .iter()
            .any(|(path, start, end)| path == &track && (*start, *end) == (4, 11))
    );

    // A pasted Unicode URL can expand past the input limit after parsing.
    let mut connection = service.connection.clone();
    connection.server_url.push_str(&format!("{segment}/").repeat(8));
    let saved = context
        .handler
        .save_external_source(SaveExternalSourceInvoke {
            name: "Deep DAV".into(),
            connection,
        })
        .await
        .unwrap();
    assert_eq!(
        saved.server_url,
        format!(
            "{}{}",
            service.connection.server_url,
            format!("{encoded_segment}/").repeat(8)
        )
    );
    context.handler.favorite_sync_runtime.shutdown_catalog_updates().await;
    context.cleanup().await;
}

#[tokio::test]
async fn webdav_library_tree_move_reassigns_directory_and_root_removal_keeps_independent_copy() {
    // T2: move evidence is a real 404 at the previous URI. The same instance is
    // then selected through the new library scope before source removal.
    use lianyin_share::structs::resource::{FileContentKey, ResourceLocator, ResourceRetention};
    let mut context = Context::new("webdav-tree-move").await;
    let service = ProtocolFixture::new(ExternalSourceKind::WebDav).await;
    *service.dav_pages.lock().unwrap() = Some(HashMap::from([
        ("/".into(), page("/", &["/Destination/"], &["/native-one.wav"], "")),
        ("/Destination/".into(), page("/Destination/", &[], &[], "")),
    ]));
    let source = context
        .handler
        .save_external_source(SaveExternalSourceInvoke {
            name: "Move".into(),
            connection: service.connection.clone(),
        })
        .await
        .unwrap();
    let added = context
        .handler
        .add_external_library(AddExternalLibraryInvoke {
            name: "Move".into(),
            source_id: source.id.clone(),
            scope: ExternalLibraryScope::WebDav { path: "/".into() },
            auto_update: false,
        })
        .await
        .unwrap();
    assert_eq!(
        finished(&mut context, &added.update.unwrap().operation_id)
            .await
            .counts
            .failed,
        0
    );
    let root = added.library_id;
    let destination = children(&context, &root).await.remove(0);
    let music = ids(&context, &root, false).remove(0);
    let instance = context
        .handler
        .db
        .external_instance_for_native(&root, "/native-one.wav")
        .unwrap()
        .unwrap();
    service.relocated.store(true, Ordering::SeqCst);
    *service.dav_pages.lock().unwrap() = Some(HashMap::from([
        ("/".into(), page("/", &["/Destination/"], &[], "")),
        (
            "/Destination/".into(),
            page("/Destination/", &[], &["/Destination/renamed.wav"], ""),
        ),
    ]));
    assert_eq!(scan(&mut context, &root).await.counts.failed, 0);
    assert!(ids(&context, &root, false).is_empty());
    assert_eq!(ids(&context, &destination.meta.id, false), vec![music.clone()]);
    assert_eq!(
        context
            .handler
            .db
            .external_instance_for_native(&root, "/Destination/renamed.wav")
            .unwrap(),
        Some(instance)
    );
    assert_eq!(
        context
            .handler
            .db
            .external_resource(instance)
            .unwrap()
            .unwrap()
            .music_id,
        music
    );

    let independent_dir = tempfile::tempdir().unwrap();
    let library = Library::new("copy".into(), independent_dir.path()).unwrap();
    context.handler.db.create_library(&library).unwrap();
    let path = independent_dir.path().join("copy.wav");
    std::fs::write(&path, &service.bytes).unwrap();
    let key = FileContentKey::from_blake3_hex(&blake3::hash(&service.bytes).to_hex().to_string()).unwrap();
    context
        .handler
        .db
        .register_acquired_music_resource(&crate::db::AcquiredMusicResourceInput {
            music_id: music.clone(),
            library_id: Some(library.meta.id.clone()),
            retention: ResourceRetention::Solidified,
            local_path: lianyin_share::normalize_path(&path),
            file_version: lianyin_media::file_identity::resource_file_version(&std::fs::metadata(&path).unwrap())
                .unwrap(),
            content_key: key.clone(),
        })
        .unwrap();
    service.blocked_propfind.enabled.store(true, Ordering::SeqCst);
    let pending = context
        .handler
        .start_catalog_update(StartCatalogUpdateInvoke {
            target: CatalogUpdateTarget::Library(root.clone()),
            request_id: uuid::Uuid::now_v7().to_string(),
        })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), service.blocked_propfind.blocked.notified())
        .await
        .unwrap();
    let removed = tokio::time::timeout(
        Duration::from_secs(2),
        context.handler.remove_library(RemoveLibraryInvoke { id: root.clone() }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(removed, RemoveLibraryReturn::Removed);
    assert_eq!(
        finished(&mut context, &pending.operation_id).await.phase,
        CatalogUpdatePhase::Aborted
    );
    context.handler.favorite_sync_runtime.shutdown_catalog_updates().await;
    assert!(
        context
            .handler
            .db
            .get_list_library(Some(vec![destination.meta.id]), &ParentFilter::Any)
            .unwrap()
            .is_empty()
    );
    assert!(context.handler.db.external_resource(instance).unwrap().is_none());
    let candidates = context.handler.db.resolve_music_resources(&music).unwrap();
    assert!(candidates.iter().any(|candidate| matches!(&candidate.locator,ResourceLocator::LocalFile {path:actual} if actual==&lianyin_share::normalize_path(&path)) && candidate.content_key==Some(key.clone())));
    assert_eq!(
        context.handler.get_external_sources().await.unwrap()[0].id,
        source.id,
        "removing a root retains its connection"
    );
    context.cleanup().await;
}
