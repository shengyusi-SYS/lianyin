//! T1 journeys through an isolated SQLite store, including reopening the same fixture.
use super::*;
use lianyin_share::structs::{
    music_list::{ListKind, MusicList, SourceType},
    playlist_order::PersistedZoneWorkspaceItem,
};

fn create_list(store: &SqliteStore, id: &str, kind: ListKind) {
    store
        .create_music_list_tx(
            &MusicList {
                id: id.into(),
                name: id.into(),
                kind,
                source_type: SourceType::Explicit,
                is_visible: true,
                ..Default::default()
            },
            &[],
        )
        .unwrap();
}

fn legacy(zone: &str, ids: &[&str]) -> PersistedZoneWorkspaceState {
    PersistedZoneWorkspaceState {
        zone_id: zone.into(),
        items: ids
            .iter()
            .map(|id| PersistedZoneWorkspaceItem { queue_id: (*id).into() })
            .collect(),
        current_queue_id: ids.first().map(|id| (*id).into()),
        last_active_queue_id: ids.last().map(|id| (*id).into()),
        ..Default::default()
    }
}

fn ids(state: &PersistedZoneWorkspaceState) -> Vec<&str> {
    state.items.iter().map(|item| item.queue_id.as_str()).collect()
}

#[test]
fn zone_shared_workspace_import_preserves_order_and_never_resurrects_empty_workspaces() {
    let dir = tempfile::tempdir().unwrap();
    let key = iroh::SecretKey::generate().public();
    let path = dir.path().join("workspace.sqlite");
    let store = SqliteStore::new(&path, key).unwrap();
    create_list(&store, "a", ListKind::Queue);
    create_list(&store, "b", ListKind::Queue);
    create_list(&store, "collection", ListKind::Collection);
    let old = legacy("zone", &["b", "missing", "collection", "a"]);
    store
        .import_legacy_zone_workspaces(&[old.clone(), legacy("empty", &[])])
        .unwrap();
    let imported = store.read_zone_workspace("zone").unwrap();
    assert_eq!(ids(&imported), ["b", "a"]);
    assert_eq!(imported.current_queue_id, None);
    assert_eq!(imported.last_active_queue_id, None);
    assert!(store.zone_workspace_contains_queue("zone", "b").unwrap());
    assert!(!store.zone_workspace_contains_queue("zone", "collection").unwrap());
    let cleared = store
        .replace_zone_workspace_items("zone", imported.revision, &[])
        .unwrap();
    assert!(cleared.items.is_empty());
    assert!(cleared.revision > imported.revision);
    drop(store);
    let reopened = SqliteStore::new(&path, key).unwrap();
    reopened
        .import_legacy_zone_workspaces(&[old, legacy("empty", &["a"])])
        .unwrap();
    assert_eq!(reopened.read_zone_workspace("zone").unwrap(), cleared);
    assert!(reopened.read_zone_workspace("empty").unwrap().items.is_empty());
    assert!(reopened.get_music_list("missing").unwrap().is_none());
    assert_eq!(
        reopened.read_zone_workspace("never-imported").unwrap(),
        legacy("never-imported", &[])
    );
}

#[test]
fn zone_shared_workspace_revision_fences_stale_reorders_and_tracks_queue_deletion() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(
        &dir.path().join("workspace.sqlite"),
        iroh::SecretKey::generate().public(),
    )
    .unwrap();
    create_list(&store, "a", ListKind::Queue);
    create_list(&store, "b", ListKind::Queue);
    store
        .import_legacy_zone_workspaces(&[legacy("zone", &["a", "b"])])
        .unwrap();
    let initial = store.read_zone_workspace("zone").unwrap();
    let moved = store
        .replace_zone_workspace_items("zone", initial.revision, &["b".into(), "a".into()])
        .unwrap();
    assert_eq!(ids(&moved), ["b", "a"]);
    assert!(moved.revision > initial.revision);
    let stale = store
        .replace_zone_workspace_items("zone", initial.revision, &["a".into()])
        .unwrap_err();
    assert_eq!(
        stale.downcast_ref::<ZoneAccessError>(),
        Some(&ZoneAccessError::StaleRevision)
    );
    assert_eq!(store.read_zone_workspace("zone").unwrap(), moved);
    assert_eq!(
        store
            .replace_zone_workspace_items("zone", moved.revision, &["b".into(), "a".into()])
            .unwrap(),
        moved
    );
    store.delete_visible_queue_tx("b").unwrap();
    let deleted = store.read_zone_workspace("zone").unwrap();
    assert_eq!(ids(&deleted), ["a"]);
    assert!(deleted.revision > moved.revision);
    assert!(!store.zone_workspace_contains_queue("zone", "b").unwrap());
    let invalid = store
        .replace_zone_workspace_items("zone", deleted.revision, &["a".into(), "a".into()])
        .unwrap_err();
    assert_eq!(
        invalid.downcast_ref::<ZoneAccessError>(),
        Some(&ZoneAccessError::InvalidRequest)
    );
    assert_eq!(store.read_zone_workspace("zone").unwrap(), deleted);
    store.remove_zone_workspace("zone").unwrap();
    assert!(store.read_zone_workspace("zone").unwrap().items.is_empty());
    assert!(store.get_music_list("a").unwrap().is_some());
}

use lianyin_share::structs::zone_control::{ZoneInputSession, ZoneWorkspaceEdit};

fn edit_request(
    caller: EndpointId,
    session: ZoneInputSession,
    sequence: u64,
    revision: u64,
    edit: ZoneWorkspaceEdit,
) -> ZoneWorkspaceEditRequest {
    ZoneWorkspaceEditRequest {
        target: ZoneTarget {
            zone_id: "zone".into(),
            host_endpoint_id: caller,
        },
        operation_id: ZoneEditOperationId { session, sequence },
        expected_revision: revision,
        edit,
    }
}

fn input_session() -> ZoneInputSession {
    ZoneInputSession {
        host_runtime_epoch: uuid::Uuid::new_v4(),
        session_id: uuid::Uuid::new_v4(),
        membership_id: uuid::Uuid::new_v4(),
    }
}

#[test]
fn zone_shared_workspace_edit_replays_move_and_retains_delete_others_after_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let caller = iroh::SecretKey::generate().public();
    let path = dir.path().join("workspace.sqlite");
    let store = SqliteStore::new(&path, caller).unwrap();
    for id in ["a", "b", "c"] {
        create_list(&store, id, ListKind::Queue);
    }
    store
        .import_legacy_zone_workspaces(&[legacy("zone", &["a", "b", "c"])])
        .unwrap();
    let initial = store.read_zone_workspace("zone").unwrap();
    let session = input_session();
    let request = edit_request(
        caller,
        session,
        1,
        initial.revision,
        ZoneWorkspaceEdit::Move {
            queue_id: "c".into(),
            before_queue_id: Some("a".into()),
        },
    );
    let first = store.commit_zone_workspace_edit(caller, &request, None).unwrap();
    assert!(first.receipt.result.as_ref().unwrap().changed);
    assert!(first.newly_processed);
    let moved = store.read_zone_workspace("zone").unwrap();
    assert_eq!(ids(&moved), ["c", "a", "b"]);
    let replay = store.commit_zone_workspace_edit(caller, &request, None).unwrap();
    assert_eq!(replay.receipt, first.receipt);
    assert!(!replay.newly_processed);
    let mut changed_payload = request.clone();
    changed_payload.expected_revision = moved.revision;
    assert_eq!(
        store
            .commit_zone_workspace_edit(caller, &changed_payload, None)
            .unwrap()
            .receipt
            .result,
        Err(ZoneEditError::OperationConflict)
    );
    let stale = edit_request(
        caller,
        session,
        2,
        initial.revision,
        ZoneWorkspaceEdit::Delete { queue_id: "b".into() },
    );
    assert_eq!(
        store
            .commit_zone_workspace_edit(caller, &stale, None)
            .unwrap()
            .receipt
            .result,
        Err(ZoneAccessError::StaleRevision.into())
    );
    assert!(store.get_music_list("b").unwrap().is_some());
    let delete = edit_request(
        caller,
        session,
        3,
        moved.revision,
        ZoneWorkspaceEdit::DeleteOthers {
            keep_queue_id: "a".into(),
        },
    );
    let deleted = store.commit_zone_workspace_edit(caller, &delete, None).unwrap();
    assert_eq!(deleted.receipt.result.as_ref().unwrap().deleted_queue_ids, ["c", "b"]);
    assert_eq!(ids(&store.read_zone_workspace("zone").unwrap()), ["a"]);
    assert!(store.get_music_list("c").unwrap().is_none());
    assert!(store.get_music_list("b").unwrap().is_none());
    drop(store);
    let reopened = SqliteStore::new(&path, caller).unwrap();
    assert_eq!(
        reopened
            .workspace_edit_result(caller, &delete.target, delete.operation_id)
            .unwrap(),
        deleted.receipt
    );
    let before = reopened.read_zone_workspace("zone").unwrap();
    let replay = reopened.commit_zone_workspace_edit(caller, &delete, None).unwrap();
    assert_eq!(replay.receipt, deleted.receipt);
    assert!(!replay.newly_processed);
    assert_eq!(reopened.read_zone_workspace("zone").unwrap(), before);
}

#[test]
fn zone_shared_workspace_edit_eviction_preserves_highwater_including_rejections() {
    let dir = tempfile::tempdir().unwrap();
    let caller = iroh::SecretKey::generate().public();
    let store = SqliteStore::new(&dir.path().join("workspace.sqlite"), caller).unwrap();
    create_list(&store, "a", ListKind::Queue);
    store.import_legacy_zone_workspaces(&[legacy("zone", &["a"])]).unwrap();
    let initial = store.read_zone_workspace("zone").unwrap();
    let session = input_session();
    let rejected = edit_request(
        caller,
        session,
        1,
        initial.revision,
        ZoneWorkspaceEdit::Delete { queue_id: "a".into() },
    );
    let first = store
        .commit_zone_workspace_edit(caller, &rejected, Some(ZoneAccessError::CapabilityDenied.into()))
        .unwrap();
    assert_eq!(first.receipt.result, Err(ZoneAccessError::CapabilityDenied.into()));
    assert!(first.newly_processed);
    let replay = store.commit_zone_workspace_edit(caller, &rejected, None).unwrap();
    assert_eq!(replay.receipt, first.receipt);
    assert!(!replay.newly_processed);
    for sequence in 2..=257 {
        let request = edit_request(
            caller,
            session,
            sequence,
            initial.revision,
            ZoneWorkspaceEdit::Move {
                queue_id: "a".into(),
                before_queue_id: None,
            },
        );
        let result = store.commit_zone_workspace_edit(caller, &request, None).unwrap();
        assert!(!result.receipt.result.unwrap().changed);
    }
    assert_eq!(
        store
            .workspace_edit_result(caller, &rejected.target, rejected.operation_id)
            .unwrap()
            .result,
        Err(ZoneEditError::OutcomeUnavailable)
    );
    let evicted = store.commit_zone_workspace_edit(caller, &rejected, None).unwrap();
    assert_eq!(evicted.receipt.result, Err(ZoneEditError::OutcomeUnavailable));
    assert!(!evicted.newly_processed);
    assert!(store.get_music_list("a").unwrap().is_some());
    assert_eq!(store.read_zone_workspace("zone").unwrap(), initial);
}
