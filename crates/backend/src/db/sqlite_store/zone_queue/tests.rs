//! T1: isolated SQLite transaction journeys; no Actor, network or user data.
use super::*;
use lianyin_share::structs::{
    music::{MusicId, MusicListEntryId},
    music_list::{ListKind, MusicList, SourceType},
    player_state::PlaybackOrderMode,
    playlist_order::{PlaylistMoveAuthorityGuard, PlaylistMoveTarget, WorkingOrderAuthorityState},
    zone_control::{ZoneInputSession, ZoneQueueEdit, ZoneTarget},
};
use uuid::Uuid;

fn fixture() -> (
    tempfile::TempDir,
    SqliteStore,
    EndpointId,
    ZoneQueueRef,
    ZoneInputSession,
) {
    let dir = tempfile::tempdir().unwrap();
    let caller = iroh::SecretKey::generate().public();
    let store = SqliteStore::new(&dir.path().join("queue.sqlite"), caller).unwrap();
    let queue = ZoneQueueRef {
        target: ZoneTarget {
            zone_id: "zone".into(),
            host_endpoint_id: caller,
        },
        queue_id: "queue".into(),
    };
    store
        .create_music_list_tx(
            &MusicList {
                id: queue.queue_id.clone(),
                name: "Original".into(),
                kind: ListKind::Queue,
                source_type: SourceType::Explicit,
                is_visible: true,
                ..Default::default()
            },
            &[music(1), music(2), music(3)],
        )
        .unwrap();
    store
        .import_legacy_zone_workspaces(&[lianyin_share::structs::playlist_order::PersistedZoneWorkspaceState {
            zone_id: queue.target.zone_id.clone(),
            items: vec![lianyin_share::structs::playlist_order::PersistedZoneWorkspaceItem {
                queue_id: queue.queue_id.clone(),
            }],
            ..Default::default()
        }])
        .unwrap();
    let session = ZoneInputSession {
        host_runtime_epoch: Uuid::new_v4(),
        session_id: Uuid::new_v4(),
        membership_id: Uuid::new_v4(),
    };
    (dir, store, caller, queue, session)
}

fn music(value: u128) -> MusicId {
    Uuid::from_u128(value).into()
}
fn rename(
    queue: &ZoneQueueRef,
    session: ZoneInputSession,
    sequence: u64,
    expected: &str,
    name: &str,
) -> ZoneQueueEditRequest {
    ZoneQueueEditRequest {
        queue: queue.clone(),
        operation_id: ZoneEditOperationId { session, sequence },
        edit: ZoneQueueEdit::Rename {
            expected_name: expected.into(),
            name: name.into(),
        },
    }
}
fn name(store: &SqliteStore, queue: &ZoneQueueRef) -> String {
    store
        .get_music_list_including_hidden(&queue.queue_id)
        .unwrap()
        .unwrap()
        .name
}
fn entries(store: &SqliteStore, queue: &ZoneQueueRef) -> Vec<MusicListEntryId> {
    store
        .read_queue_working_order_window(&queue.queue_id, 0, 20)
        .unwrap()
        .into_iter()
        .map(|(entry, _)| entry)
        .collect()
}

#[test]
fn zone_shared_queue_transaction_append_preserves_rename_and_move_conditions() {
    let (_dir, store, caller, queue, session) = fixture();
    let initial = entries(&store, &queue);
    let meta = store.get_queue_working_order_meta(&queue.queue_id).unwrap().unwrap();
    let context = PlaylistMoveAuthorityGuard {
        queue_id: queue.queue_id.clone(),
        working_order_epoch: meta.current_epoch,
        authority_revision: meta.authority_revision,
        order_mode: PlaybackOrderMode::Sequential,
        working_state: WorkingOrderAuthorityState::Ready,
        current_base_kind: meta.current_base_kind,
        shuffle_base_kind: None,
    };
    store.list_music_append(&queue.queue_id, &[music(4)]).unwrap();
    let appended = entries(&store, &queue)[3].clone();
    let renamed = store
        .commit_zone_queue_edit(caller, &rename(&queue, session, 1, "Original", "Renamed"), None)
        .unwrap();
    assert!(renamed.receipt.result.as_ref().unwrap().changed);
    assert!(renamed.newly_processed);
    assert_eq!(name(&store, &queue), "Renamed");
    assert!(
        store
            .get_queue_working_order_meta(&queue.queue_id)
            .unwrap()
            .unwrap()
            .authority_revision
            > meta.authority_revision
    );
    let moved = store
        .commit_zone_queue_edit(
            caller,
            &ZoneQueueEditRequest {
                queue: queue.clone(),
                operation_id: ZoneEditOperationId { session, sequence: 2 },
                edit: ZoneQueueEdit::Move {
                    entry_id: initial[2].clone(),
                    target: PlaylistMoveTarget::Head,
                    context,
                },
            },
            None,
        )
        .unwrap();
    assert!(moved.receipt.result.unwrap().changed);
    let expected = vec![initial[2].clone(), initial[0].clone(), initial[1].clone(), appended];
    assert_eq!(entries(&store, &queue), expected);
    let conflict = store
        .commit_zone_queue_edit(caller, &rename(&queue, session, 3, "Original", "Overwrite"), None)
        .unwrap();
    assert_eq!(
        conflict.receipt.result,
        Err(ZoneEditError::NameConflict {
            current_name: "Renamed".into()
        })
    );
    assert_eq!(name(&store, &queue), "Renamed");
    assert_eq!(entries(&store, &queue), expected);

    // Historical/source-generated names were not constrained by the new-name
    // input limit. Comparing that existing value must still permit a short name.
    let legacy_name = format!("Lib: {}", "x".repeat(70));
    store.rename_visible_queue(&queue.queue_id, &legacy_name).unwrap();
    let shortened = store
        .commit_zone_queue_edit(caller, &rename(&queue, session, 4, &legacy_name, "Short"), None)
        .unwrap();
    assert!(shortened.receipt.result.unwrap().changed);
    assert_eq!(name(&store, &queue), "Short");
}

#[test]
fn zone_shared_queue_transaction_replays_original_result_and_rejects_changed_payload() {
    let (_dir, store, caller, queue, session) = fixture();
    let request = rename(&queue, session, 1, "Original", "Committed");
    let first = store.commit_zone_queue_edit(caller, &request, None).unwrap();
    assert!(first.receipt.result.is_ok());
    let duplicate = store.commit_zone_queue_edit(caller, &request, None).unwrap();
    assert_eq!(duplicate.receipt, first.receipt);
    assert!(!duplicate.newly_processed);
    let conflict = store
        .commit_zone_queue_edit(caller, &rename(&queue, session, 1, "Original", "Other"), None)
        .unwrap();
    assert_eq!(conflict.receipt.result, Err(ZoneEditError::OperationConflict));
    assert_eq!(name(&store, &queue), "Committed");
    let rejected_request = rename(&queue, session, 2, "Committed", "Forbidden");
    let rejected = store
        .commit_zone_queue_edit(
            caller,
            &rejected_request,
            Some(ZoneAccessError::CapabilityDenied.into()),
        )
        .unwrap();
    assert_eq!(rejected.receipt.result, Err(ZoneAccessError::CapabilityDenied.into()));
    assert!(rejected.newly_processed);
    let after_permission_change = store.commit_zone_queue_edit(caller, &rejected_request, None).unwrap();
    assert_eq!(after_permission_change.receipt, rejected.receipt);
    assert!(!after_permission_change.newly_processed);
    assert_eq!(
        store
            .queue_edit_result(caller, &queue, rejected_request.operation_id)
            .unwrap(),
        rejected.receipt
    );
    assert_eq!(name(&store, &queue), "Committed");
}

#[test]
fn zone_shared_queue_transaction_eviction_keeps_highwater_and_callers_independent() {
    let (_dir, store, caller, queue, session) = fixture();
    let first = rename(&queue, session, 1, "Original", "Name-1");
    assert!(
        store
            .commit_zone_queue_edit(caller, &first, None)
            .unwrap()
            .receipt
            .result
            .is_ok()
    );
    for sequence in 2..=257 {
        let request = rename(
            &queue,
            session,
            sequence,
            &format!("Name-{}", sequence - 1),
            &format!("Name-{sequence}"),
        );
        assert!(
            store
                .commit_zone_queue_edit(caller, &request, None)
                .unwrap()
                .receipt
                .result
                .is_ok()
        );
    }
    assert_eq!(
        store
            .queue_edit_result(caller, &queue, first.operation_id)
            .unwrap()
            .result,
        Err(ZoneEditError::OutcomeUnavailable)
    );
    let old = store.commit_zone_queue_edit(caller, &first, None).unwrap();
    assert_eq!(old.receipt.result, Err(ZoneEditError::OutcomeUnavailable));
    assert!(!old.newly_processed);
    assert_eq!(name(&store, &queue), "Name-257");
    let second_caller = iroh::SecretKey::generate().public();
    let second_session = ZoneInputSession {
        session_id: Uuid::new_v4(),
        membership_id: Uuid::new_v4(),
        ..session
    };
    let independent = rename(&queue, second_session, 1, "Name-257", "Second caller");
    assert!(
        store
            .commit_zone_queue_edit(second_caller, &independent, None)
            .unwrap()
            .receipt
            .result
            .is_ok()
    );
    assert_eq!(name(&store, &queue), "Second caller");
    let retained = rename(&queue, session, 257, "Name-256", "Name-257");
    assert!(
        store
            .queue_edit_result(caller, &queue, retained.operation_id)
            .unwrap()
            .result
            .is_ok()
    );
    assert_eq!(entries(&store, &queue).len(), 3);
}

#[test]
fn zone_shared_queue_transaction_shuffle_move_changes_working_order_only() {
    let (_dir, store, caller, queue, session) = fixture();
    let initial = entries(&store, &queue);
    let meta = store.get_queue_working_order_meta(&queue.queue_id).unwrap().unwrap();
    let mut playback = store.get_queue_playback_state(&queue.queue_id).unwrap().unwrap();
    playback.order_mode = PlaybackOrderMode::Shuffle;
    playback.shuffle_base_kind = Some(meta.current_base_kind);
    playback.shuffle_seed = Some(7);
    store.upsert_queue_playback_state(&playback).unwrap();
    let mut context = PlaylistMoveAuthorityGuard {
        queue_id: queue.queue_id.clone(),
        working_order_epoch: meta.current_epoch,
        authority_revision: meta.authority_revision,
        order_mode: PlaybackOrderMode::Sequential,
        working_state: WorkingOrderAuthorityState::Ready,
        current_base_kind: meta.current_base_kind,
        shuffle_base_kind: None,
    };
    let request = |context, sequence| ZoneQueueEditRequest {
        queue: queue.clone(),
        operation_id: ZoneEditOperationId { session, sequence },
        edit: ZoneQueueEdit::Move {
            entry_id: initial[2].clone(),
            target: PlaylistMoveTarget::Head,
            context,
        },
    };
    let stale = store
        .commit_zone_queue_edit(caller, &request(context.clone(), 1), None)
        .unwrap();
    assert_eq!(stale.receipt.result, Err(ZoneEditError::OrderContextChanged));
    assert_eq!(entries(&store, &queue), initial);
    context.order_mode = PlaybackOrderMode::Shuffle;
    context.shuffle_base_kind = playback.shuffle_base_kind;
    let moved = store
        .commit_zone_queue_edit(caller, &request(context, 2), None)
        .unwrap();
    assert!(moved.receipt.result.unwrap().changed);
    assert_eq!(
        entries(&store, &queue),
        vec![initial[2].clone(), initial[0].clone(), initial[1].clone()]
    );
    assert_eq!(
        store.get_list_music_ids(&queue.queue_id).unwrap(),
        vec![music(1), music(2), music(3)]
    );
}

fn remove_request(
    queue: &ZoneQueueRef,
    session: ZoneInputSession,
    sequence: u64,
    entry_id: MusicListEntryId,
) -> ZoneQueueEditRequest {
    ZoneQueueEditRequest {
        queue: queue.clone(),
        operation_id: ZoneEditOperationId { session, sequence },
        edit: ZoneQueueEdit::Remove { entry_id },
    }
}

#[test]
fn zone_shared_queue_remove_stable_entry_is_idempotent_without_reverting_order() {
    let (_dir, store, caller, queue, session) = fixture();
    store
        .import_legacy_zone_workspaces(&[lianyin_share::structs::playlist_order::PersistedZoneWorkspaceState {
            zone_id: queue.target.zone_id.clone(),
            items: vec![lianyin_share::structs::playlist_order::PersistedZoneWorkspaceItem {
                queue_id: queue.queue_id.clone(),
            }],
            ..Default::default()
        }])
        .unwrap();
    let original = entries(&store, &queue);
    let request = remove_request(&queue, session, 1, original[1].clone());
    let removed = store.commit_zone_queue_edit(caller, &request, None).unwrap();
    let commit = removed.receipt.result.as_ref().unwrap();
    assert!(removed.newly_processed && commit.changed);
    assert!(commit.version.is_some());
    assert_eq!(entries(&store, &queue), [original[0].clone(), original[2].clone()]);
    let playback = store.get_queue_playback_state(&queue.queue_id).unwrap().unwrap();
    assert_eq!(playback.current_entry_id, Some(original[0].clone()));
    let replay = store.commit_zone_queue_edit(caller, &request, None).unwrap();
    assert_eq!(replay.receipt, removed.receipt);
    assert!(!replay.newly_processed);
    let absent = store
        .commit_zone_queue_edit(caller, &remove_request(&queue, session, 2, original[1].clone()), None)
        .unwrap();
    let absent_commit = absent.receipt.result.unwrap();
    assert!(!absent_commit.changed);
    assert_eq!(absent_commit.version, commit.version);
    assert_eq!(
        store.get_queue_playback_state(&queue.queue_id).unwrap().unwrap(),
        playback
    );
    assert_eq!(entries(&store, &queue), [original[0].clone(), original[2].clone()]);
}

#[test]
fn zone_shared_queue_remove_last_entry_retains_terminal_after_queue_and_workspace_membership_gone() {
    let (dir, store, caller, queue, session) = fixture();
    store
        .import_legacy_zone_workspaces(&[lianyin_share::structs::playlist_order::PersistedZoneWorkspaceState {
            zone_id: queue.target.zone_id.clone(),
            items: vec![lianyin_share::structs::playlist_order::PersistedZoneWorkspaceItem {
                queue_id: queue.queue_id.clone(),
            }],
            ..Default::default()
        }])
        .unwrap();
    let original = entries(&store, &queue);
    for (index, entry) in original[..2].iter().enumerate() {
        assert!(
            store
                .commit_zone_queue_edit(
                    caller,
                    &remove_request(&queue, session, index as u64 + 1, entry.clone()),
                    None
                )
                .unwrap()
                .receipt
                .result
                .unwrap()
                .changed
        );
    }
    let before = store.read_zone_workspace(&queue.target.zone_id).unwrap();
    let request = remove_request(&queue, session, 3, original[2].clone());
    let deleted = store.commit_zone_queue_edit(caller, &request, None).unwrap();
    let commit = deleted.receipt.result.as_ref().unwrap();
    assert!(deleted.newly_processed && commit.changed);
    assert_eq!(commit.version, None);
    assert!(store.get_music_list(&queue.queue_id).unwrap().is_none());
    let after = store.read_zone_workspace(&queue.target.zone_id).unwrap();
    assert!(after.items.is_empty());
    assert!(after.revision > before.revision);
    drop(store);
    let reopened = SqliteStore::new(&dir.path().join("queue.sqlite"), caller).unwrap();
    assert_eq!(
        reopened
            .queue_edit_result(caller, &queue, request.operation_id)
            .unwrap(),
        deleted.receipt
    );
    let replay = reopened.commit_zone_queue_edit(caller, &request, None).unwrap();
    assert_eq!(replay.receipt, deleted.receipt);
    assert!(!replay.newly_processed);
    assert_eq!(reopened.read_zone_workspace(&queue.target.zone_id).unwrap(), after);
    assert!(reopened.get_music_list(&queue.queue_id).unwrap().is_none());
}

use lianyin_share::structs::{
    invoke::QueueInsertPosition,
    music::{Music, MusicMeta},
    request::SharedMusicSummary,
    resource::{ResourceInstanceId, ResourceReadConstraint},
    sharing::RemoteSource,
    zone_control::{
        ZoneQueueDirectCandidate, ZoneQueueDirectCandidateKind, ZoneQueueSourceReference, ZoneQueueSubmission,
        ZoneQueueSubmissionEntry,
    },
};

fn queue_version(store: &SqliteStore, queue: &ZoneQueueRef) -> ZoneQueueReadVersion {
    ZoneQueueReadVersion {
        baseline_revision: store
            .get_music_list(&queue.queue_id)
            .unwrap()
            .unwrap()
            .baseline_revision,
        working_order: store.get_queue_working_order_meta(&queue.queue_id).unwrap(),
    }
}

fn submitted_summary(id: MusicId, title: &str) -> SharedMusicSummary {
    SharedMusicSummary {
        requested_music_id: id.clone(),
        resolved_music_id: id.clone(),
        meta: MusicMeta {
            id,
            title: title.into(),
            ..Default::default()
        },
        catalog_metadata: None,
        known_empty_groups: Vec::new(),
    }
}

fn submitted_entry(id: MusicId, origin: &str) -> ZoneQueueSubmissionEntry {
    ZoneQueueSubmissionEntry {
        local_member_id: None,
        origin: None,
        file: None,
        audio_source: None,
        music_id: id.clone(),
        direct_candidates: vec![ZoneQueueDirectCandidate {
            kind: ZoneQueueDirectCandidateKind::File,
            resource: ResourceReadConstraint {
                instance_id: Some(ResourceInstanceId::new()),
                ..Default::default()
            },
        }],
        original_sources: vec![ZoneQueueSourceReference {
            source: RemoteSource {
                endpoint_id: origin.into(),
                remote_id: id,
            },
            resource: ResourceReadConstraint::default(),
        }],
    }
}

fn append_request(
    queue: &ZoneQueueRef,
    session: ZoneInputSession,
    sequence: u64,
    summaries: Vec<SharedMusicSummary>,
    entries: Vec<ZoneQueueSubmissionEntry>,
) -> ZoneQueueEditRequest {
    ZoneQueueEditRequest {
        queue: queue.clone(),
        operation_id: ZoneEditOperationId { session, sequence },
        edit: ZoneQueueEdit::Append {
            content: ZoneQueueSubmission { summaries, entries },
            position: QueueInsertPosition::End,
        },
    }
}

#[test]
fn opened_audio_links_append_to_one_queue_and_keep_replayable_occurrences() {
    use lianyin_share::structs::{
        audio_input::QueueAudioSource,
        zone_control::{SourceQueueReusePolicy, ZoneQueueSource, ZoneWorkspaceEdit, ZoneWorkspaceEditRequest},
    };

    let (_dir, store, host, queue, session) = fixture();
    let open = |address: &str, sequence| {
        let url = crate::music_player::audio_input::queue::network_address(address).unwrap();
        let source = QueueAudioSource::Link { url: url.to_string() };
        let id = crate::music_player::audio_input::queue::music_id(&source);
        let receipt = store
            .commit_zone_workspace_edit(
                host,
                &ZoneWorkspaceEditRequest {
                    target: queue.target.clone(),
                    operation_id: ZoneEditOperationId { session, sequence },
                    expected_revision: store.read_zone_workspace(&queue.target.zone_id).unwrap().revision,
                    edit: ZoneWorkspaceEdit::Create {
                        name: "Network audio".into(),
                        source: Some(ZoneQueueSource {
                            endpoint_id: host,
                            source_type: SourceType::Explicit,
                            source_filter: serde_json::json!({"audio_links": true}),
                            reuse_policy: SourceQueueReusePolicy::AppendMissing,
                        }),
                        copy_state: None,
                        content: ZoneQueueSubmission {
                            summaries: vec![submitted_summary(id.clone(), "Station")],
                            entries: vec![ZoneQueueSubmissionEntry {
                                local_member_id: None,
                                origin: None,
                                file: None,
                                music_id: id.clone(),
                                direct_candidates: vec![],
                                original_sources: vec![],
                                audio_source: Some(source.clone()),
                            }],
                        },
                    },
                },
                None,
            )
            .unwrap()
            .receipt
            .result
            .unwrap();
        (receipt.created_queue.unwrap(), id, source)
    };
    let (first, id, source) = open("https://example.com/live#player", 1);
    let (second, _, _) = open("https://example.com/next", 2);
    let (replay, _, _) = open("https://EXAMPLE.com/live", 3);
    assert_eq!(second.queue, first.queue);
    assert_eq!(replay.entry_ids, first.entry_ids);
    let stored = store.read_list_submission_entries(&first.queue.id).unwrap();
    assert_eq!(stored.len(), 2);
    let (_, entry) = stored.into_iter().find(|(_, entry)| entry.music_id == id).unwrap();
    assert_eq!(entry.audio_source, Some(source));
    let tracks = store.read_zone_queue_source_music(&[id]).unwrap();
    assert_eq!(tracks[0].meta.title, "Station");
    assert!(tracks[0].candidates.is_empty());
    let songs = store
        .search_musics_exact(
            "Station",
            0,
            10,
            &SortField::Title,
            &lianyin_share::structs::music_list::SortOrder::Asc,
        )
        .unwrap();
    assert!(songs.items.is_empty());
}

#[test]
fn zone_shared_workspace_source_reuse_preserves_occurrences_and_edited_order() {
    use lianyin_share::structs::zone_control::{
        SourceQueueReusePolicy, ZoneQueueSource, ZoneWorkspaceEdit, ZoneWorkspaceEditRequest,
    };
    let (_dir, store, _host, queue, session) = fixture();
    let caller = iroh::SecretKey::generate().public();
    let provider = iroh::SecretKey::generate().public().to_string();
    let a = music(480);
    let b = music(481);
    let content = ZoneQueueSubmission {
        summaries: vec![submitted_summary(a.clone(), "A"), submitted_summary(b.clone(), "B")],
        entries: vec![
            submitted_entry(a.clone(), &caller.to_string()),
            submitted_entry(b, &caller.to_string()),
            submitted_entry(a, &provider),
        ],
    };
    let request = ZoneWorkspaceEditRequest {
        target: queue.target.clone(),
        operation_id: ZoneEditOperationId { session, sequence: 1 },
        expected_revision: store.read_zone_workspace(&queue.target.zone_id).unwrap().revision,
        edit: ZoneWorkspaceEdit::Create {
            source: Some(ZoneQueueSource {
                endpoint_id: caller,
                source_type: SourceType::Library,
                source_filter: serde_json::json!({"library_id": "source-library"}),
                reuse_policy: SourceQueueReusePolicy::SameMembers,
            }),
            name: "Library".into(),
            content,
            copy_state: None,
        },
    };
    let encoded = serde_json::to_value(&request).unwrap();
    assert_eq!(encoded["edit"]["source"]["reuse_policy"], "same_members");
    let mut old = encoded.clone();
    old["edit"].as_object_mut().unwrap().remove("source");
    assert!(matches!(
        serde_json::from_value::<ZoneWorkspaceEditRequest>(old).unwrap().edit,
        ZoneWorkspaceEdit::Create { source: None, .. }
    ));
    let mut request: ZoneWorkspaceEditRequest = serde_json::from_value(encoded).unwrap();
    let first = store.commit_zone_workspace_edit(caller, &request, None).unwrap();
    let prepared = first.receipt.result.as_ref().unwrap().created_queue.as_ref().unwrap();
    let actual = ZoneQueueRef {
        target: queue.target.clone(),
        queue_id: prepared.queue.id.clone(),
    };
    let original_entries = prepared.entry_ids.clone();
    let saved = store
        .get_music_list_including_hidden(&actual.queue_id)
        .unwrap()
        .unwrap();
    assert_eq!(saved.source_type, SourceType::RemoteLibraryWorkspaceSnapshot);
    assert_eq!(
        saved.source_filter,
        Some(serde_json::json!({"library_id": "source-library", "endpoint_id": caller.to_string()}))
    );
    let original_music = store.get_list_music_ids(&actual.queue_id).unwrap();
    let original_bindings = store
        .get_queue_entry_sources(&actual.queue_id, &original_entries)
        .unwrap();
    assert_eq!(
        original_bindings[&original_entries[0]].submitter,
        RemoteSource {
            endpoint_id: caller.to_string(),
            remote_id: music(480)
        }
    );
    assert_eq!(
        original_bindings[&original_entries[0]].original_sources[0]
            .source
            .endpoint_id,
        caller.to_string()
    );
    assert_eq!(
        original_bindings[&original_entries[2]].original_sources[0]
            .source
            .endpoint_id,
        provider
    );

    let meta = store.get_queue_working_order_meta(&actual.queue_id).unwrap().unwrap();
    store
        .commit_zone_queue_edit(
            caller,
            &ZoneQueueEditRequest {
                queue: actual.clone(),
                operation_id: ZoneEditOperationId { session, sequence: 1 },
                edit: ZoneQueueEdit::Move {
                    entry_id: original_entries[1].clone(),
                    target: PlaylistMoveTarget::Head,
                    context: PlaylistMoveAuthorityGuard {
                        queue_id: actual.queue_id.clone(),
                        working_order_epoch: meta.current_epoch,
                        authority_revision: meta.authority_revision,
                        order_mode: PlaybackOrderMode::Sequential,
                        working_state: WorkingOrderAuthorityState::Ready,
                        current_base_kind: meta.current_base_kind,
                        shuffle_base_kind: None,
                    },
                },
            },
            None,
        )
        .unwrap()
        .receipt
        .result
        .unwrap();
    let edited_order = entries(&store, &actual);
    let workspace = store.read_zone_workspace(&queue.target.zone_id).unwrap();
    request.operation_id.sequence = 2;
    request.expected_revision = workspace.revision;
    // A known route is an offer, not the identity of the selected occurrence.
    if let ZoneWorkspaceEdit::Create { content, .. } = &mut request.edit {
        content.entries[1].direct_candidates.clear();
        content.entries[1].original_sources[0].source.endpoint_id = provider.clone();
    }
    let second = store.commit_zone_workspace_edit(caller, &request, None).unwrap();
    let reused = second.receipt.result.as_ref().unwrap().created_queue.as_ref().unwrap();
    assert_eq!(
        reused.queue.id, actual.queue_id,
        "a new point-play must reuse its source Queue"
    );
    assert_eq!(
        reused.entry_ids, original_entries,
        "selection maps source occurrences, not working-order positions"
    );
    assert_eq!(entries(&store, &actual), edited_order);
    let refreshed = store
        .get_queue_entry_sources(&actual.queue_id, &original_entries)
        .unwrap();
    let middle = &refreshed[&original_entries[1]];
    assert!(middle.direct_candidates.is_empty());
    assert_eq!(middle.original_sources[0].source.endpoint_id, provider);
    assert_eq!(refreshed[&original_entries[0]], original_bindings[&original_entries[0]]);
    assert_eq!(
        store
            .get_music_list_including_hidden(&actual.queue_id)
            .unwrap()
            .unwrap()
            .source_filter,
        saved.source_filter
    );

    assert_eq!(store.read_zone_workspace(&queue.target.zone_id).unwrap(), workspace);
    assert_eq!(
        store
            .commit_zone_workspace_edit(caller, &request, None)
            .unwrap()
            .receipt,
        second.receipt
    );

    // A source membership change rebuilds the contents, retaining the Queue ID.
    if let ZoneWorkspaceEdit::Create { content, .. } = &mut request.edit {
        content.summaries.push(submitted_summary(music(482), "C"));
        content.entries.push(submitted_entry(music(482), &caller.to_string()));
    }
    request.operation_id.sequence = 3;
    let changed = store.commit_zone_workspace_edit(caller, &request, None).unwrap();
    let rebuilt = changed.receipt.result.unwrap().created_queue.unwrap();
    assert_eq!(rebuilt.queue.id, actual.queue_id);
    assert_eq!(rebuilt.entry_ids.len(), 4);
    let c = store
        .get_local_ids_by_remote_ids(&caller.to_string(), &[music(482).as_str()])
        .unwrap()[music(482).as_str()]
    .clone();
    assert_eq!(
        store.get_list_music_ids(&actual.queue_id).unwrap(),
        vec![
            original_music[0].clone(),
            original_music[1].clone(),
            original_music[2].clone(),
            c
        ]
    );
    let rebuilt_bindings = store
        .get_queue_entry_sources(&actual.queue_id, &rebuilt.entry_ids)
        .unwrap();
    assert_eq!(
        rebuilt_bindings[&rebuilt.entry_ids[0]],
        original_bindings[&original_entries[0]]
    );
    assert_eq!(
        rebuilt_bindings[&rebuilt.entry_ids[2]],
        original_bindings[&original_entries[2]]
    );
    assert_eq!(rebuilt_bindings[&rebuilt.entry_ids[3]].submitter.remote_id, music(482));

    // The cache page submits only the file key to another host. Changing
    // this constraint must not silently reuse a normal playback occurrence.
    let file = lianyin_share::structs::zone_control::ZoneSelectedFile::Content(
        lianyin_share::structs::resource::FileContentKey::from_blake3_hex(&"2a".repeat(32)).unwrap(),
    );
    if let ZoneWorkspaceEdit::Create { content, .. } = &mut request.edit {
        content.entries[1].file = Some(file.clone());
        assert!(content.entries[1].direct_candidates.is_empty());
    }
    request.operation_id.sequence = 4;
    request.expected_revision = store.read_zone_workspace(&queue.target.zone_id).unwrap().revision;
    let request: ZoneWorkspaceEditRequest = serde_json::from_slice(&serde_json::to_vec(&request).unwrap()).unwrap();
    let pinned = store
        .commit_zone_workspace_edit(caller, &request, None)
        .unwrap()
        .receipt
        .result
        .unwrap()
        .created_queue
        .unwrap();
    let restored = store.read_list_submission_entries(&pinned.queue.id).unwrap();
    assert_eq!(restored[1].1.file.as_ref(), Some(&file));
    assert!(restored[1].1.direct_candidates.is_empty());
}

#[test]
fn zone_shared_workspace_source_scope_separates_endpoints_and_zones() {
    use lianyin_share::structs::zone_control::{
        SourceQueueReusePolicy, ZoneQueueSource, ZoneWorkspaceEdit, ZoneWorkspaceEditRequest,
    };
    let (_dir, store, _host, queue, session) = fixture();
    let caller = iroh::SecretKey::generate().public();
    let provider = iroh::SecretKey::generate().public();
    let other = iroh::SecretKey::generate().public();
    let scope = ZoneQueueSource::from_scope(
        caller,
        SourceType::RemoteLibraryWorkspaceSnapshot,
        serde_json::json!({"endpoint_id": provider.to_string(), "library_id": "same-id"}),
        SourceQueueReusePolicy::SameMembers,
    )
    .unwrap();
    assert_eq!(
        scope,
        ZoneQueueSource::from_scope(
            provider,
            SourceType::Library,
            serde_json::json!({"library_id": "same-id"}),
            SourceQueueReusePolicy::SameMembers
        )
        .unwrap()
    );
    let mut request = ZoneWorkspaceEditRequest {
        target: queue.target.clone(),
        operation_id: ZoneEditOperationId { session, sequence: 1 },
        expected_revision: store.read_zone_workspace(&queue.target.zone_id).unwrap().revision,
        edit: ZoneWorkspaceEdit::Create {
            source: Some(scope.clone()),
            name: "Same library".into(),
            copy_state: None,
            content: ZoneQueueSubmission {
                summaries: vec![submitted_summary(music(483), "Song")],
                entries: vec![submitted_entry(music(483), &provider.to_string())],
            },
        },
    };
    let first = store
        .commit_zone_workspace_edit(caller, &request, None)
        .unwrap()
        .receipt
        .result
        .unwrap();
    let first = first.created_queue.unwrap();
    request.operation_id.sequence = 2;
    request.expected_revision = store.read_zone_workspace(&queue.target.zone_id).unwrap().revision;
    if let ZoneWorkspaceEdit::Create {
        source: Some(source), ..
    } = &mut request.edit
    {
        source.endpoint_id = other;
    }
    let second = store
        .commit_zone_workspace_edit(caller, &request, None)
        .unwrap()
        .receipt
        .result
        .unwrap()
        .created_queue
        .unwrap();
    assert_ne!(
        first.queue.id, second.queue.id,
        "equal IDs from different source clients are different scopes"
    );
    let revision = store.read_zone_workspace(&queue.target.zone_id).unwrap().revision;
    request.target.zone_id = "other-zone".into();
    request.operation_id.sequence = 1;
    request.expected_revision = 0;
    if let ZoneWorkspaceEdit::Create { source, .. } = &mut request.edit {
        *source = Some(scope);
    }
    let third = store
        .commit_zone_workspace_edit(caller, &request, None)
        .unwrap()
        .receipt
        .result
        .unwrap()
        .created_queue
        .unwrap();
    assert_ne!(third.queue.id, first.queue.id, "another Zone owns an independent Queue");
    request.target = queue.target.clone();
    request.operation_id.sequence = 3;
    request.expected_revision = revision;
    let again = store
        .commit_zone_workspace_edit(caller, &request, None)
        .unwrap()
        .receipt
        .result
        .unwrap()
        .created_queue
        .unwrap();
    assert_eq!(again.queue.id, first.queue.id);
    assert_eq!(store.read_zone_workspace("other-zone").unwrap().items.len(), 1);
}

#[test]
fn zone_shared_workspace_create_commits_sources_and_replays_same_queue() {
    use lianyin_share::structs::zone_control::{ZoneWorkspaceEdit, ZoneWorkspaceEditRequest};
    let (dir, store, host, queue, session) = fixture();
    let caller = iroh::SecretKey::generate().public();
    let origin = iroh::SecretKey::generate().public().to_string();
    let music_id = music(490);
    let first = submitted_entry(music_id.clone(), &origin);
    let second = submitted_entry(music_id.clone(), &origin);
    let before = store.read_zone_workspace(&queue.target.zone_id).unwrap();
    let request = ZoneWorkspaceEditRequest {
        target: queue.target.clone(),
        operation_id: ZoneEditOperationId { session, sequence: 1 },
        expected_revision: before.revision,
        edit: ZoneWorkspaceEdit::Create {
            source: None,
            name: "Shared selection".into(),
            copy_state: None,
            content: ZoneQueueSubmission {
                summaries: vec![submitted_summary(music_id.clone(), "New song")],
                entries: vec![first.clone(), second.clone()],
            },
        },
    };
    let submitted = store.commit_zone_workspace_edit(caller, &request, None).unwrap();
    let commit = submitted.receipt.result.as_ref().unwrap();
    let created = commit.created_queue.as_ref().unwrap();
    assert_eq!(created.queue.name, "Shared selection");
    assert_eq!(created.entry_ids.len(), 2);
    assert_ne!(created.entry_ids[0], created.entry_ids[1]);
    let committed = store.read_zone_workspace(&queue.target.zone_id).unwrap();
    assert_eq!(committed.revision, commit.revision);
    assert!(commit.revision > before.revision);
    assert_eq!(committed.items.last().unwrap().queue_id, created.queue.id);
    assert_eq!(
        store
            .read_queue_working_order_window(&created.queue.id, 0, 10)
            .unwrap()
            .into_iter()
            .map(|(entry, _)| entry)
            .collect::<Vec<_>>(),
        created.entry_ids
    );
    let bindings = store
        .get_queue_entry_sources(&created.queue.id, &created.entry_ids)
        .unwrap();
    for (id, expected) in created.entry_ids.iter().zip([first, second]) {
        assert_eq!(
            bindings[id].submitter,
            RemoteSource {
                endpoint_id: caller.to_string(),
                remote_id: music_id.clone()
            }
        );
        assert_eq!(bindings[id].direct_candidates, expected.direct_candidates);
        assert_eq!(bindings[id].original_sources, expected.original_sources);
    }
    assert_eq!(
        created.version,
        queue_version(
            &store,
            &ZoneQueueRef {
                target: queue.target.clone(),
                queue_id: created.queue.id.clone()
            }
        )
    );
    assert!(submitted.localization.is_some());
    // A previously persisted Create predates the optional copy state field.
    store
        .conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE zone_workspace_receipt SET payload = json_remove(payload, '$.edit.copy_state') WHERE zone_id = ?1",
            [&queue.target.zone_id],
        )
        .unwrap();
    drop(store);
    let store = SqliteStore::new(&dir.path().join("queue.sqlite"), host).unwrap();
    let replay = store.commit_zone_workspace_edit(caller, &request, None).unwrap();
    assert_eq!(replay.receipt, submitted.receipt);
    assert!(!replay.newly_processed);
    assert!(replay.localization.is_none());
    assert_eq!(store.read_zone_workspace(&queue.target.zone_id).unwrap(), committed);
    assert_eq!(
        store
            .get_queue_entry_sources(&created.queue.id, &created.entry_ids)
            .unwrap(),
        bindings
    );

    let mut invalid = request.clone();
    invalid.operation_id.sequence = 2;
    invalid.expected_revision = committed.revision;
    if let ZoneWorkspaceEdit::Create { content, .. } = &mut invalid.edit {
        content.entries.push(submitted_entry(music(491), &origin));
    }
    let queues_before = store
        .get_music_lists_by_kind_including_hidden(&ListKind::Queue)
        .unwrap();
    let rejected = store.commit_zone_workspace_edit(caller, &invalid, None).unwrap();
    assert_eq!(rejected.receipt.result, Err(ZoneAccessError::InvalidRequest.into()));
    assert!(rejected.localization.is_none());
    assert_eq!(
        store
            .get_music_lists_by_kind_including_hidden(&ListKind::Queue)
            .unwrap(),
        queues_before
    );
    assert_eq!(store.read_zone_workspace(&queue.target.zone_id).unwrap(), committed);
    assert!(
        store
            .get_local_ids_by_remote_ids(&caller.to_string(), &[music(491).as_str()])
            .unwrap()
            .is_empty()
    );
}

#[test]
fn zone_shared_source_fork_keeps_per_entry_bindings() {
    let (_dir, store, host, queue, session) = fixture();
    store.list_music_replace_all(&queue.queue_id, &[]).unwrap();
    let caller = iroh::SecretKey::generate().public();
    let origin_a = iroh::SecretKey::generate().public().to_string();
    let origin_b = iroh::SecretKey::generate().public().to_string();
    let id = music(492);
    let submitted = store
        .commit_zone_queue_edit(
            caller,
            &append_request(
                &queue,
                session,
                1,
                vec![submitted_summary(id.clone(), "Repeated")],
                vec![submitted_entry(id.clone(), &origin_a), submitted_entry(id, &origin_b)],
            ),
            None,
        )
        .unwrap();
    let inserted = submitted.receipt.result.unwrap().inserted_entries;
    let bindings = store.get_queue_entry_sources(&queue.queue_id, &inserted).unwrap();
    let target = MusicList {
        id: "fork".into(),
        kind: ListKind::Queue,
        ..Default::default()
    };
    let copied = store.copy_queue_tx(&queue.queue_id, &target, &inserted).unwrap();
    let new_ids = inserted
        .iter()
        .map(|id| copied.entry_id_map[id].clone())
        .collect::<Vec<_>>();
    let copied_bindings = store.get_queue_entry_sources(&target.id, &new_ids).unwrap();
    for (old_id, new_id) in inserted.iter().zip(&new_ids) {
        assert_ne!(old_id, new_id);
        assert_eq!(copied_bindings.get(new_id), Some(&bindings[old_id]));
    }
    let source_content = store
        .read_queue_submission_entries(&lianyin_share::structs::zone_control::ZoneQueueContentRequest {
            queue: queue.clone(),
            read: lianyin_share::structs::zone_control::ZoneQueueContentRead::Entries {
                entry_ids: inserted.clone(),
            },
            expected_version: Some(queue_version(&store, &queue)),
        })
        .unwrap();
    let saved = MusicList {
        id: "saved".into(),
        kind: ListKind::Collection,
        ..Default::default()
    };
    store
        .replace_list_submission_tx(
            &saved,
            &ZoneQueueSubmission {
                summaries: Vec::new(),
                entries: source_content.entries,
            },
            host,
        )
        .unwrap();
    let saved_ids = store.get_list_entry_ids(&saved.id).unwrap();
    let saved_bindings = store.get_queue_entry_sources(&saved.id, &saved_ids).unwrap();
    assert_eq!(
        store.get_list_music_ids(&saved.id).unwrap(),
        store.get_list_music_ids(&queue.queue_id).unwrap()
    );
    for (old, saved) in inserted.iter().zip(&saved_ids) {
        let binding = &saved_bindings[saved];
        assert!(binding.direct_candidates.is_empty());
        assert_eq!(binding.original_sources.len(), 2);
        assert_eq!(binding.original_sources[0].source, bindings[old].submitter);
        assert_eq!(
            binding.original_sources[0].resource,
            bindings[old].direct_candidates[0].resource
        );
        assert_eq!(binding.original_sources[1], bindings[old].original_sources[0]);
    }
    store.delete_visible_queue_tx(&queue.queue_id).unwrap();
    assert_eq!(
        store.get_queue_entry_sources(&target.id, &new_ids).unwrap(),
        copied_bindings
    );
    assert_eq!(
        store.get_queue_entry_sources(&saved.id, &saved_ids).unwrap(),
        saved_bindings
    );

    // Re-materializing this content replaces the complete order. The old
    // shuffle and sorted-baseline labels must not outlive that replacement.
    let reversed = new_ids.iter().rev().cloned().collect::<Vec<_>>();
    store
        .replace_queue_sorted_working_order(
            &target.id,
            &reversed,
            &lianyin_share::structs::music_list::SortField::Title,
            &lianyin_share::structs::music_list::SortOrder::Desc,
            store.get_music_list(&target.id).unwrap().unwrap().baseline_revision,
        )
        .unwrap();
    store
        .upsert_queue_playback_state(&lianyin_share::structs::player_state::QueuePlaybackState {
            queue_id: target.id.clone(),
            order_mode: lianyin_share::structs::player_state::PlaybackOrderMode::Shuffle,
            current_entry_id: Some(new_ids[1].clone()),
            last_entry_id: Some(new_ids[0].clone()),
            shuffle_seed: Some(7),
            shuffle_base_kind: Some(WorkingBaseKind::SortedBaseline),
        })
        .unwrap();
    let content = ZoneQueueSubmission {
        summaries: Vec::new(),
        entries: store
            .read_list_submission_entries(&saved.id)
            .unwrap()
            .into_iter()
            .map(|(_, entry)| entry)
            .collect(),
    };
    store.replace_list_submission_tx(&target, &content, host).unwrap();
    let rebuilt = store.get_list_entry_ids(&target.id).unwrap();
    let playback = store.get_queue_playback_state(&target.id).unwrap().unwrap();
    assert_eq!(
        playback.order_mode,
        lianyin_share::structs::player_state::PlaybackOrderMode::Sequential
    );
    assert_eq!(playback.current_entry_id.as_ref(), rebuilt.first());
    assert!(
        playback.last_entry_id.is_none() && playback.shuffle_seed.is_none() && playback.shuffle_base_kind.is_none()
    );
    let sorted = store.get_queue_sorted_baseline_meta(&target.id).unwrap().unwrap();
    assert_eq!(
        sorted.sort_field,
        lianyin_share::structs::music_list::SortField::SortOrder
    );
    assert_eq!(sorted.sort_order, lianyin_share::structs::music_list::SortOrder::Asc);
    assert_eq!(store.read_queue_sorted_baseline_entry_ids(&target.id).unwrap(), rebuilt);
    let rebuilt_sources = store.get_queue_entry_sources(&target.id, &rebuilt).unwrap();
    for (saved, rebuilt) in saved_ids.iter().zip(&rebuilt) {
        assert_eq!(
            rebuilt_sources[rebuilt].original_sources,
            saved_bindings[saved].original_sources
        );
    }
}

#[test]
fn zone_shared_source_append_keeps_duplicate_entry_bindings_and_replay_preserves_later_edits() {
    let (_dir, store, _host, queue, session) = fixture();
    let caller = iroh::SecretKey::generate().public();
    let origin_a = iroh::SecretKey::generate().public().to_string();
    let origin_b = iroh::SecretKey::generate().public().to_string();
    let remote_id = music(500);
    let first_entry = submitted_entry(remote_id.clone(), &origin_a);
    let second_entry = submitted_entry(remote_id.clone(), &origin_b);
    let initial = entries(&store, &queue);
    let request = append_request(
        &queue,
        session,
        1,
        vec![submitted_summary(remote_id.clone(), "Submitted")],
        vec![first_entry.clone(), second_entry.clone()],
    );
    let first = store.commit_zone_queue_edit(caller, &request, None).unwrap();
    assert_eq!(
        first.receipt.result.as_ref().unwrap().version,
        Some(queue_version(&store, &queue))
    );
    let inserted = first.receipt.result.as_ref().unwrap().inserted_entries.clone();
    assert_eq!(inserted.len(), 2);
    assert_ne!(inserted[0], inserted[1]);
    assert_eq!(entries(&store, &queue), [initial.clone(), inserted.clone()].concat());
    let bindings = store.get_queue_entry_sources(&queue.queue_id, &inserted).unwrap();
    for (entry_id, submitted) in inserted.iter().zip([&first_entry, &second_entry]) {
        let binding = &bindings[entry_id];
        assert_eq!(
            binding.submitter,
            RemoteSource {
                endpoint_id: caller.to_string(),
                remote_id: remote_id.clone()
            }
        );
        assert_eq!(binding.direct_candidates, submitted.direct_candidates);
        assert_eq!(binding.original_sources, submitted.original_sources);
    }
    let local_id = store
        .get_local_ids_by_remote_ids(&caller.to_string(), &[remote_id.as_str()])
        .unwrap()[remote_id.as_str()]
    .clone();
    let mut meta = store.get_music_metadata_updates(&[local_id.clone()]).unwrap().remove(0);
    assert_eq!(meta.title, "Submitted");
    meta.title = "Newer local edit".into();
    store
        .update_music_metadata(&Music {
            meta,
            ..Default::default()
        })
        .unwrap();
    let renamed = store
        .commit_zone_queue_edit(caller, &rename(&queue, session, 2, "Original", "Later name"), None)
        .unwrap();
    assert!(renamed.receipt.result.is_ok());
    let added = append_request(
        &queue,
        session,
        3,
        vec![submitted_summary(music(501), "Later append")],
        vec![submitted_entry(music(501), &origin_a)],
    );
    assert!(
        store
            .commit_zone_queue_edit(caller, &added, None)
            .unwrap()
            .receipt
            .result
            .is_ok()
    );
    let before_replay = entries(&store, &queue);
    let version_before_replay = queue_version(&store, &queue);
    let replay = store.commit_zone_queue_edit(caller, &request, None).unwrap();
    assert_eq!(replay.receipt, first.receipt);
    assert!(!replay.newly_processed);
    assert_eq!(entries(&store, &queue), before_replay);
    assert_eq!(queue_version(&store, &queue), version_before_replay);
    assert_eq!(name(&store, &queue), "Later name");
    assert_eq!(
        store.get_music_metadata_updates(&[local_id]).unwrap()[0].title,
        "Newer local edit"
    );
    assert_eq!(
        store.get_queue_entry_sources(&queue.queue_id, &inserted).unwrap(),
        bindings
    );
}

#[test]
fn zone_shared_source_append_rejects_incomplete_batch_and_persists_bindings_until_entry_deletion() {
    let (dir, store, host, queue, session) = fixture();
    let caller = iroh::SecretKey::generate().public();
    let origin = iroh::SecretKey::generate().public().to_string();
    let first_id = music(600);
    let second_id = music(601);
    let initial = entries(&store, &queue);
    let incomplete = append_request(
        &queue,
        session,
        1,
        vec![submitted_summary(first_id.clone(), "First")],
        vec![
            submitted_entry(first_id.clone(), &origin),
            submitted_entry(second_id.clone(), &origin),
        ],
    );
    let version_before_rejection = queue_version(&store, &queue);
    let rejected = store.commit_zone_queue_edit(caller, &incomplete, None).unwrap();
    assert_eq!(rejected.receipt.result, Err(ZoneAccessError::InvalidRequest.into()));
    assert_eq!(entries(&store, &queue), initial);
    assert_eq!(queue_version(&store, &queue), version_before_rejection);
    assert!(
        store
            .get_local_ids_by_remote_ids(&caller.to_string(), &[first_id.as_str(), second_id.as_str()])
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .get_queue_entry_sources(&queue.queue_id, &initial)
            .unwrap()
            .is_empty()
    );
    let valid = append_request(
        &queue,
        session,
        2,
        vec![
            submitted_summary(first_id.clone(), "First"),
            submitted_summary(second_id.clone(), "Second"),
        ],
        vec![submitted_entry(first_id, &origin), submitted_entry(second_id, &origin)],
    );
    let accepted = store.commit_zone_queue_edit(caller, &valid, None).unwrap();
    assert_eq!(
        accepted.receipt.result.as_ref().unwrap().version,
        Some(queue_version(&store, &queue))
    );
    let inserted = accepted.receipt.result.unwrap().inserted_entries;
    assert_eq!(inserted.len(), 2);
    let bindings = store.get_queue_entry_sources(&queue.queue_id, &inserted).unwrap();
    assert_eq!(bindings.len(), 2);
    drop(store);
    let reopened = SqliteStore::new(&dir.path().join("queue.sqlite"), host).unwrap();
    assert_eq!(
        reopened.get_queue_entry_sources(&queue.queue_id, &inserted).unwrap(),
        bindings
    );
    // The serving owner's direct declaration contradicts this summary's
    // selected bytes: remote_decision classifies it as an actual stale slot.
    use lianyin_share::structs::resource::{DirectResourceFact, DirectResourceInstance, FileContentKey};
    let fresh_id = music(610);
    let stale_id = music(611);
    let mut stale_summary = submitted_summary(stale_id.clone(), "Must not be adopted");
    stale_summary.meta.content_key = Some(FileContentKey::from_blake3_hex(&"a".repeat(64)).unwrap());
    stale_summary.meta.resource_facts.push(DirectResourceFact {
        issuer: caller.to_string(),
        scope: stale_id.clone(),
        revision: 2,
        permanent_count: 1,
        single: Some(DirectResourceInstance {
            instance_id: ResourceInstanceId::new(),
            revision: 2,
            content_key: Some(FileContentKey::from_blake3_hex(&"b".repeat(64)).unwrap()),
            source_basis: None,
        }),
    });
    let stale_request = append_request(
        &queue,
        session,
        3,
        vec![submitted_summary(fresh_id.clone(), "Must roll back too"), stale_summary],
        vec![
            submitted_entry(fresh_id.clone(), &origin),
            submitted_entry(stale_id.clone(), &origin),
        ],
    );
    let mut catalog_before = reopened.get_all_music_ids().unwrap();
    catalog_before.sort();
    let metadata_before = reopened.get_music_metadata_updates(&catalog_before).unwrap();
    let entries_before = entries(&reopened, &queue);
    let version_before = queue_version(&reopened, &queue);
    let stale = reopened.commit_zone_queue_edit(caller, &stale_request, None).unwrap();
    assert_eq!(stale.receipt.result, Err(ZoneAccessError::StaleRevision.into()));
    assert!(stale.newly_processed);
    assert!(stale.localization.is_none());
    let mut catalog_after = reopened.get_all_music_ids().unwrap();
    catalog_after.sort();
    assert_eq!(catalog_after, catalog_before);
    assert_eq!(
        reopened.get_music_metadata_updates(&catalog_before).unwrap(),
        metadata_before
    );
    assert!(
        reopened
            .get_local_ids_by_remote_ids(&caller.to_string(), &[fresh_id.as_str(), stale_id.as_str()])
            .unwrap()
            .is_empty()
    );
    assert_eq!(entries(&reopened, &queue), entries_before);
    assert_eq!(queue_version(&reopened, &queue), version_before);
    assert_eq!(
        reopened.get_queue_entry_sources(&queue.queue_id, &inserted).unwrap(),
        bindings
    );
    let repeated = reopened.commit_zone_queue_edit(caller, &stale_request, None).unwrap();
    assert_eq!(repeated.receipt, stale.receipt);
    assert!(!repeated.newly_processed);
    assert!(repeated.localization.is_none());
    assert_eq!(queue_version(&reopened, &queue), version_before);
    assert!(
        reopened
            .commit_zone_queue_edit(caller, &remove_request(&queue, session, 4, inserted[0].clone()), None)
            .unwrap()
            .receipt
            .result
            .unwrap()
            .changed
    );
    let remaining = reopened.get_queue_entry_sources(&queue.queue_id, &inserted).unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[&inserted[1]], bindings[&inserted[1]]);
    reopened.delete_visible_queue_tx(&queue.queue_id).unwrap();
    assert!(
        reopened
            .get_queue_entry_sources(&queue.queue_id, &inserted)
            .unwrap()
            .is_empty()
    );
}

// T1: one copy journey preserves occurrence identity across all order owners,
// and rejects malformed copied state before creating any target rows.
#[test]
fn zone_shared_workspace_copy_preserves_orders_recovery_and_sources_atomically() {
    use lianyin_share::structs::{
        music_list::{SortField, SortOrder},
        player_state::QueuePlaybackState,
        playlist_order::WorkingOrderOrigin,
        zone_control::{ZoneQueueContentRead, ZoneQueueContentRequest, ZoneWorkspaceEdit, ZoneWorkspaceEditRequest},
    };
    let (_dir, store, host, queue, session) = fixture();
    let caller = iroh::SecretKey::generate().public();
    let origin_a = iroh::SecretKey::generate().public().to_string();
    let origin_b = iroh::SecretKey::generate().public().to_string();
    let source_create = ZoneWorkspaceEditRequest {
        target: queue.target.clone(),
        operation_id: ZoneEditOperationId { session, sequence: 1 },
        expected_revision: store.read_zone_workspace(&queue.target.zone_id).unwrap().revision,
        edit: ZoneWorkspaceEdit::Create {
            source: None,
            name: "Copy source".into(),
            content: ZoneQueueSubmission {
                summaries: vec![submitted_summary(music(901), "A"), submitted_summary(music(902), "B")],
                entries: vec![
                    submitted_entry(music(901), &origin_a),
                    submitted_entry(music(902), &origin_a),
                    submitted_entry(music(901), &origin_b),
                ],
            },
            copy_state: None,
        },
    };
    let source = store
        .commit_zone_workspace_edit(caller, &source_create, None)
        .unwrap()
        .receipt
        .result
        .unwrap()
        .created_queue
        .unwrap();
    // The existing explicit-cover key shares the local immutable cover cache.
    let mut source_list = store.get_music_list(&source.queue.id).unwrap().unwrap();
    source_list.cover = "explicit-copy-cover".into();
    store.create_music_list(&source_list).unwrap();
    let ids = &source.entry_ids;
    let sorted = vec![ids[1].clone(), ids[0].clone(), ids[2].clone()];
    let working = vec![ids[2].clone(), ids[1].clone(), ids[0].clone()];
    {
        let mut conn = store.conn.lock().unwrap();
        let tx = conn.transaction().unwrap();
        SqliteStore::replace_queue_sorted_baseline_with_entries_in_tx(
            &tx,
            &source.queue.id,
            &sorted,
            &SortField::Title,
            &SortOrder::Desc,
            source.version.baseline_revision,
        )
        .unwrap();
        SqliteStore::replace_queue_working_order_with_entries_and_base_kind_in_tx(
            &tx,
            &source.queue.id,
            &working,
            WorkingOrderOrigin::Custom,
            Some(WorkingBaseKind::SortedBaseline),
        )
        .unwrap();
        tx.commit().unwrap();
    }
    let playback = QueuePlaybackState {
        queue_id: source.queue.id.clone(),
        order_mode: PlaybackOrderMode::Shuffle,
        current_entry_id: Some(ids[2].clone()),
        last_entry_id: Some(ids[0].clone()),
        shuffle_seed: Some(71),
        shuffle_base_kind: Some(WorkingBaseKind::SortedBaseline),
    };
    store.upsert_queue_playback_state(&playback).unwrap();
    let source_ref = ZoneQueueRef {
        target: queue.target.clone(),
        queue_id: source.queue.id.clone(),
    };
    let read = ZoneQueueContentRequest {
        queue: source_ref.clone(),
        read: ZoneQueueContentRead::CopySnapshot,
        expected_version: None,
    };
    let snapshot = store.read_queue_submission_entries(&read).unwrap();
    let source_state = snapshot.copy_state.clone().unwrap();
    let source_bindings = store.get_queue_entry_sources(&source.queue.id, ids).unwrap();
    let source_music = store.get_list_music_ids(&source.queue.id).unwrap();
    let source_workspace = store.read_zone_workspace(&queue.target.zone_id).unwrap();
    let target = ZoneTarget {
        host_endpoint_id: host,
        zone_id: "target".into(),
    };
    let target_before = store.read_zone_workspace(&target.zone_id).unwrap();
    let mut request = ZoneWorkspaceEditRequest {
        target: target.clone(),
        operation_id: ZoneEditOperationId { session, sequence: 1 },
        expected_revision: target_before.revision,
        edit: ZoneWorkspaceEdit::Create {
            source: None,
            name: "Copy".into(),
            content: ZoneQueueSubmission {
                summaries: vec![],
                entries: snapshot.entries,
            },
            copy_state: Some(source_state.clone()),
        },
    };
    let receipt = store.commit_zone_workspace_edit(host, &request, None).unwrap().receipt;
    let copied = receipt.result.as_ref().unwrap().created_queue.as_ref().unwrap();
    let new_ids = &copied.entry_ids;
    assert_eq!(
        store.get_music_list(&copied.queue.id).unwrap().unwrap().cover,
        "explicit-copy-cover"
    );
    assert_eq!(store.get_list_music_ids(&copied.queue.id).unwrap(), source_music);
    assert_eq!(new_ids.len(), 3);
    assert!(new_ids.iter().all(|id| !ids.contains(id)));
    assert_eq!(
        store
            .read_queue_working_order_window(&copied.queue.id, 0, 10)
            .unwrap()
            .into_iter()
            .map(|(id, _)| id)
            .collect::<Vec<_>>(),
        vec![new_ids[2].clone(), new_ids[1].clone(), new_ids[0].clone()]
    );
    assert_eq!(
        store.read_queue_sorted_baseline_entry_ids(&copied.queue.id).unwrap(),
        vec![new_ids[1].clone(), new_ids[0].clone(), new_ids[2].clone()]
    );
    let copied_order = store.get_queue_working_order_meta(&copied.queue.id).unwrap().unwrap();
    assert_eq!(copied_order.origin, WorkingOrderOrigin::Custom);
    assert_eq!(copied_order.current_base_kind, WorkingBaseKind::SortedBaseline);
    let copied_sorted = store.get_queue_sorted_baseline_meta(&copied.queue.id).unwrap().unwrap();
    assert_eq!(
        (copied_sorted.sort_field, copied_sorted.sort_order),
        (SortField::Title, SortOrder::Desc)
    );
    assert_eq!(
        store.get_queue_playback_state(&copied.queue.id).unwrap().unwrap(),
        QueuePlaybackState {
            queue_id: copied.queue.id.clone(),
            order_mode: PlaybackOrderMode::Shuffle,
            current_entry_id: Some(new_ids[2].clone()),
            last_entry_id: Some(new_ids[0].clone()),
            shuffle_seed: Some(71),
            shuffle_base_kind: Some(WorkingBaseKind::SortedBaseline),
        }
    );
    let bindings = store.get_queue_entry_sources(&copied.queue.id, new_ids).unwrap();
    for (index, origin) in [origin_a.clone(), origin_a, origin_b].iter().enumerate() {
        assert!(
            bindings[&new_ids[index]]
                .original_sources
                .iter()
                .any(|reference| &reference.source.endpoint_id == origin)
        );
    }
    assert_eq!(
        store.commit_zone_workspace_edit(host, &request, None).unwrap().receipt,
        receipt
    );
    let source_after = store.read_queue_submission_entries(&read).unwrap();
    assert_eq!(source_after.copy_state, Some(source_state));
    assert_eq!(source_after.version, snapshot.version);
    assert_eq!(
        store.get_queue_entry_sources(&source.queue.id, ids).unwrap(),
        source_bindings
    );
    assert_eq!(
        store.read_zone_workspace(&queue.target.zone_id).unwrap(),
        source_workspace
    );
    let target_after = store.read_zone_workspace(&target.zone_id).unwrap();
    assert_eq!(
        target_after.items.iter().map(|item| &item.queue_id).collect::<Vec<_>>(),
        vec![&copied.queue.id]
    );
    request.operation_id.sequence = 2;
    request.expected_revision = target_after.revision;
    if let ZoneWorkspaceEdit::Create {
        copy_state: Some(state),
        ..
    } = &mut request.edit
    {
        state.working_entry_ids[0] = state.working_entry_ids[1].clone();
    }
    let before_lists = store
        .get_music_lists_by_kind_including_hidden(&ListKind::Queue)
        .unwrap();
    assert_eq!(
        store
            .commit_zone_workspace_edit(host, &request, None)
            .unwrap()
            .receipt
            .result,
        Err(ZoneAccessError::InvalidRequest.into())
    );
    assert_eq!(store.read_zone_workspace(&target.zone_id).unwrap(), target_after);
    assert_eq!(
        store
            .get_music_lists_by_kind_including_hidden(&ListKind::Queue)
            .unwrap(),
        before_lists
    );
}

// T1: mode changes and receipts commit with the actual order and preserve its
// recorded sorted baseline, stable occurrences and retained sources.
#[test]
fn zone_shared_queue_playback_order_restores_sorted_baseline_without_replaying_shuffle() {
    use lianyin_share::structs::music_list::SortOrder;

    let (_dir, store, caller, queue, session) = fixture();
    let list = store.get_music_list(&queue.queue_id).unwrap().unwrap();
    let baseline = vec![music(1), music(2), music(1), music(3)];
    let origin = iroh::SecretKey::generate().public().to_string();
    store
        .replace_list_submission_tx(
            &list,
            &ZoneQueueSubmission {
                summaries: vec![],
                entries: baseline.iter().map(|id| submitted_entry(id.clone(), &origin)).collect(),
            },
            caller,
        )
        .unwrap();
    let ids = store.get_list_entry_ids(&queue.queue_id).unwrap();
    let bindings = store.get_queue_entry_sources(&queue.queue_id, &ids).unwrap();
    // A previously recorded sorted baseline may have been manually rearranged.
    let sorted = vec![ids[3].clone(), ids[1].clone(), ids[2].clone(), ids[0].clone()];
    store
        .replace_queue_sorted_working_order(
            &queue.queue_id,
            &sorted,
            &SortField::Title,
            &SortOrder::Asc,
            queue_version(&store, &queue).baseline_revision,
        )
        .unwrap();
    let mut playback = store.get_queue_playback_state(&queue.queue_id).unwrap().unwrap();
    playback.current_entry_id = Some(ids[2].clone());
    playback.last_entry_id = Some(ids[1].clone());
    store.upsert_queue_playback_state(&playback).unwrap();
    let initial = queue_version(&store, &queue);
    let mut request = ZoneQueueEditRequest {
        queue: queue.clone(),
        operation_id: ZoneEditOperationId { session, sequence: 1 },
        edit: ZoneQueueEdit::SetPlaybackOrder {
            expected_version: initial.clone(),
            mode: PlaybackOrderMode::Shuffle,
        },
    };
    let first_request = request.clone();
    let first = store.commit_zone_queue_edit(caller, &request, None).unwrap();
    assert!(first.receipt.result.as_ref().unwrap().changed);
    let shuffled = entries(&store, &queue);
    assert_eq!(shuffled.first(), Some(&ids[2]));
    assert_eq!(shuffled.len(), ids.len());
    assert_eq!(
        shuffled.iter().collect::<HashSet<_>>(),
        ids.iter().collect::<HashSet<_>>()
    );
    let shuffled_state = store.get_queue_playback_state(&queue.queue_id).unwrap().unwrap();
    assert_eq!(shuffled_state.order_mode, PlaybackOrderMode::Shuffle);
    assert_eq!(shuffled_state.current_entry_id, playback.current_entry_id);
    assert_eq!(shuffled_state.last_entry_id, playback.last_entry_id);
    assert!(shuffled_state.shuffle_seed.is_some());
    assert_eq!(shuffled_state.shuffle_base_kind, Some(WorkingBaseKind::SortedBaseline));
    assert_eq!(store.get_queue_entry_sources(&queue.queue_id, &ids).unwrap(), bindings);
    let shuffled_version = queue_version(&store, &queue);
    assert_ne!(shuffled_version, initial);

    request.operation_id.sequence = 2;
    request.edit = ZoneQueueEdit::SetPlaybackOrder {
        expected_version: shuffled_version.clone(),
        mode: PlaybackOrderMode::Shuffle,
    };
    assert!(
        !store
            .commit_zone_queue_edit(caller, &request, None)
            .unwrap()
            .receipt
            .result
            .unwrap()
            .changed
    );
    assert_eq!(entries(&store, &queue), shuffled);
    assert_eq!(queue_version(&store, &queue), shuffled_version);
    assert_eq!(
        store.get_queue_playback_state(&queue.queue_id).unwrap(),
        Some(shuffled_state)
    );

    request.operation_id.sequence = 3;
    request.edit = ZoneQueueEdit::SetPlaybackOrder {
        expected_version: shuffled_version,
        mode: PlaybackOrderMode::Sequential,
    };
    assert!(
        store
            .commit_zone_queue_edit(caller, &request, None)
            .unwrap()
            .receipt
            .result
            .unwrap()
            .changed
    );
    assert_eq!(entries(&store, &queue), sorted);
    assert_eq!(
        store.read_queue_sorted_baseline_entry_ids(&queue.queue_id).unwrap(),
        sorted
    );
    assert_eq!(
        store.get_queue_playback_state(&queue.queue_id).unwrap(),
        Some(playback.clone())
    );
    let restored_version = queue_version(&store, &queue);
    assert_eq!(
        restored_version.working_order.as_ref().unwrap().current_base_kind,
        WorkingBaseKind::SortedBaseline
    );
    let replay = store.commit_zone_queue_edit(caller, &first_request, None).unwrap();
    assert!(!replay.newly_processed);
    assert_eq!(replay.receipt, first.receipt);

    request.operation_id.sequence = 4;
    request.edit = ZoneQueueEdit::SetPlaybackOrder {
        expected_version: initial,
        mode: PlaybackOrderMode::Shuffle,
    };
    assert_eq!(
        store
            .commit_zone_queue_edit(caller, &request, None)
            .unwrap()
            .receipt
            .result,
        Err(ZoneAccessError::StaleRevision.into())
    );
    assert_eq!(entries(&store, &queue), sorted);
    assert_eq!(queue_version(&store, &queue), restored_version);
    assert_eq!(store.get_queue_playback_state(&queue.queue_id).unwrap(), Some(playback));
    assert_eq!(store.get_list_entry_ids(&queue.queue_id).unwrap(), ids);
    assert_eq!(store.get_list_music_ids(&queue.queue_id).unwrap(), baseline);
    assert_eq!(store.get_queue_entry_sources(&queue.queue_id, &ids).unwrap(), bindings);
}

// T1: one admitted sort/reset journey preserves occurrence bindings and rejects
// stale replacements without replaying old orders. Restrictions live at the host.
#[test]
fn zone_shared_queue_sort_and_reset_keep_occurrences_and_reject_stale_version() {
    use lianyin_share::structs::{
        music::Music,
        music_list::{SortField, SortOrder},
    };
    let (_dir, store, caller, queue, session) = fixture();
    let mut z = Music::default();
    z.meta.id = music(1);
    z.meta.title = "Zulu".into();
    let mut a = Music::default();
    a.meta.id = music(2);
    a.meta.title = "Alpha".into();
    store.batch_insert_music(vec![z, a]).unwrap();
    let list = store.get_music_list(&queue.queue_id).unwrap().unwrap();
    let baseline = vec![music(1), music(2), music(1), music(3)];
    store.create_music_list_tx(&list, &baseline).unwrap();
    let origin = iroh::SecretKey::generate().public().to_string();
    store
        .replace_list_submission_tx(
            &list,
            &ZoneQueueSubmission {
                summaries: vec![],
                entries: baseline.iter().map(|id| submitted_entry(id.clone(), &origin)).collect(),
            },
            caller,
        )
        .unwrap();
    let ids = store.get_list_entry_ids(&queue.queue_id).unwrap();
    let bindings = store.get_queue_entry_sources(&queue.queue_id, &ids).unwrap();
    let playback = store.get_queue_playback_state(&queue.queue_id).unwrap();
    let workspace = store.read_zone_workspace(&queue.target.zone_id).unwrap();
    let initial = queue_version(&store, &queue);
    let mut request = ZoneQueueEditRequest {
        queue: queue.clone(),
        operation_id: ZoneEditOperationId { session, sequence: 1 },
        edit: ZoneQueueEdit::Sort {
            expected_version: initial.clone(),
            sort_field: SortField::Title,
            sort_order: SortOrder::Asc,
        },
    };
    let first_request = request.clone();
    let sorted = store.commit_zone_queue_edit(caller, &request, None).unwrap();
    assert!(sorted.receipt.result.as_ref().unwrap().changed);
    let expected = vec![ids[1].clone(), ids[0].clone(), ids[2].clone(), ids[3].clone()];
    assert_eq!(entries(&store, &queue), expected);
    assert_eq!(
        store.read_queue_sorted_baseline_entry_ids(&queue.queue_id).unwrap(),
        expected
    );
    let window = store.query_zone_queue_window(&queue.queue_id, 0, 0, None).unwrap();
    assert_eq!(
        (window.sort_field, window.sort_order),
        (SortField::Title, SortOrder::Asc)
    );
    assert_eq!(store.get_list_music_ids(&queue.queue_id).unwrap(), baseline);
    assert_eq!(store.get_list_entry_ids(&queue.queue_id).unwrap(), ids);
    assert_eq!(store.get_queue_entry_sources(&queue.queue_id, &ids).unwrap(), bindings);
    assert_eq!(store.get_queue_playback_state(&queue.queue_id).unwrap(), playback);
    assert_eq!(store.read_zone_workspace(&queue.target.zone_id).unwrap(), workspace);

    // A new operation carrying the old full version cannot replace the sorted state.
    request.operation_id.sequence = 2;
    request.edit = ZoneQueueEdit::Sort {
        expected_version: initial,
        sort_field: SortField::SortOrder,
        sort_order: SortOrder::Asc,
    };
    assert_eq!(
        store
            .commit_zone_queue_edit(caller, &request, None)
            .unwrap()
            .receipt
            .result,
        Err(ZoneAccessError::StaleRevision.into())
    );
    assert_eq!(entries(&store, &queue), expected);
    assert_eq!(queue_version(&store, &queue), window.read_version);

    request.operation_id.sequence = 3;
    request.edit = ZoneQueueEdit::Sort {
        expected_version: window.read_version,
        sort_field: SortField::SortOrder,
        sort_order: SortOrder::Asc,
    };
    let reset = store.commit_zone_queue_edit(caller, &request, None).unwrap();
    assert!(reset.receipt.result.unwrap().changed);
    assert_eq!(entries(&store, &queue), ids);
    let window = store.query_zone_queue_window(&queue.queue_id, 0, 0, None).unwrap();
    assert_eq!(
        (window.sort_field, window.sort_order),
        (SortField::SortOrder, SortOrder::Asc)
    );
    assert_eq!(store.get_queue_entry_sources(&queue.queue_id, &ids).unwrap(), bindings);
    assert_eq!(store.get_queue_playback_state(&queue.queue_id).unwrap(), playback);
    assert_eq!(store.read_zone_workspace(&queue.target.zone_id).unwrap(), workspace);

    let replay = store.commit_zone_queue_edit(caller, &first_request, None).unwrap();
    assert_eq!(replay.receipt, sorted.receipt);
    assert!(!replay.newly_processed);
    assert_eq!(
        entries(&store, &queue),
        ids,
        "old sort receipt must not reapply after reset"
    );

    // Invalid fields must be rejected by the same transaction used by remote edits.
    for (sequence, field) in [(4, SortField::Random), (5, SortField::FileModified)] {
        request.operation_id.sequence = sequence;
        request.edit = ZoneQueueEdit::Sort {
            expected_version: window.read_version.clone(),
            sort_field: field,
            sort_order: SortOrder::Asc,
        };
        assert_eq!(
            store
                .commit_zone_queue_edit(caller, &request, None)
                .unwrap()
                .receipt
                .result,
            Err(ZoneAccessError::InvalidRequest.into())
        );
    }
    let mut shuffled = playback.unwrap();
    shuffled.order_mode = PlaybackOrderMode::Shuffle;
    shuffled.shuffle_seed = Some(7);
    shuffled.shuffle_base_kind = Some(WorkingBaseKind::DefaultBaseline);
    store.upsert_queue_playback_state(&shuffled).unwrap();
    request.operation_id.sequence = 6;
    request.edit = ZoneQueueEdit::Sort {
        expected_version: window.read_version.clone(),
        sort_field: SortField::Title,
        sort_order: SortOrder::Asc,
    };
    assert_eq!(
        store
            .commit_zone_queue_edit(caller, &request, None)
            .unwrap()
            .receipt
            .result,
        Err(ZoneEditError::OrderContextChanged)
    );
    assert_eq!(queue_version(&store, &queue), window.read_version);
    assert_eq!(entries(&store, &queue), ids);
}
