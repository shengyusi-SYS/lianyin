//! T1: synthetic resources, real observation/adoption/SQLite/query/queue-source owners.
//! Only temporary fixtures are used. No transport or user directories.
use super::*;
use iroh::SecretKey;
use lianyin_share::structs::{
    invoke::{CompleteSourceDescriptor, SourceSortDescriptor},
    library::Library,
    music::{ArtistCredit, Music, ReleaseEvidence},
    music_list::{MusicList, SortField, SortOrder},
    query::{AlbumSortField, ArtistSortField, CatalogObjectRef, CatalogViewScope, GetAlbumTracksQuery},
    resource::ResourceFileVersion,
};

fn store() -> (tempfile::TempDir, SqliteStore) {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&dir.path().join("catalog.db"), SecretKey::generate().public()).unwrap();
    (dir, store)
}
fn library(store: &SqliteStore, id: &str) {
    let mut library = Library::default();
    library.meta.id = id.into();
    library.meta.name = id.into();
    library.private.shared = true;
    store.create_library(&library).unwrap();
}
fn track(root: &str, title: &str, disc: u32, number: u32) -> Music {
    let mut music = Music::default();
    music.meta.id = MusicId::new();
    music.meta.title = title.into();
    music.meta.album = "Release".into();
    music.meta.album_artist = "AC/DC".into();
    music.meta.artist = "AC/DC".into();
    music.meta.artists = vec!["AC/DC".into(), "Guest".into()];
    music.meta.artist_credit = ArtistCredit {
        display: "AC/DC feat. Guest".into(),
        members: vec![
            ArtistCreditMember {
                name: "AC/DC".into(),
                ..Default::default()
            },
            ArtistCreditMember {
                name: "Guest".into(),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    music.meta.disc_number = disc;
    music.meta.track_number = number;
    music.meta.release = ReleaseEvidence {
        release_date: "2024-03".into(),
        track_total: Some(8),
        ..Default::default()
    };
    music.private.library_id = Some(root.into());
    music.private.local_path = format!("/synthetic/{root}/{title}.flac");
    music
}
fn admit(store: &SqliteStore, music: &Music) {
    let observation = store
        .observe_local_resource(
            music,
            ResourceFileVersion {
                size: 100,
                modified_ns: Some(1),
            },
        )
        .unwrap();
    let task = store.claim_resource_metadata_for_refresh(observation).unwrap().unwrap();
    assert!(store.commit_resource_metadata(&task, music).unwrap().is_some());
    assert!(store.finish_resource_metadata(&task, true).unwrap());
}
#[test]
fn catalog_identification_scoped_multidisc_detail_and_complete_queue_keep_existing_sequence() {
    let (_dir, store) = store();
    library(&store, "root-a");
    library(&store, "root-b");
    let first = track("root-a", "First", 1, 2);
    let second = track("root-a", "Second", 2, 1);
    let other = track("root-b", "Outside", 1, 1);
    for music in [&second, &other, &first] {
        admit(&store, music);
    }
    let old_ids = vec![second.meta.id.clone(), first.meta.id.clone(), second.meta.id.clone()];
    let queue = MusicList {
        id: Uuid::now_v7().to_string(),
        name: "Existing".into(),
        ..Default::default()
    };
    store.create_music_list_tx(&queue, &old_ids).unwrap();
    let albums = store
        .query_albums("root-a", 0, 20, true, &AlbumSortField::Name, &SortOrder::Asc)
        .unwrap();
    assert_eq!(albums.total, 1);
    let album = &albums.items[0];
    assert_eq!(album.track_count, 2);
    assert_eq!(album.expected_tracks, Some(8));
    assert_eq!(album.known_positions, 2);
    let reference = CatalogObjectRef {
        object_id: album.object_id.clone(),
        scope: album.scope.clone(),
    };
    let page = store
        .catalog_album_detail(&GetAlbumTracksQuery {
            object_id: reference.object_id.clone(),
            scope: reference.scope.clone(),
            limit: 1,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(page.total, 2);
    assert!(page.has_more);
    assert_eq!(page.tracks[0].id, first.meta.id);
    assert!(page.artists.iter().any(|artist| artist.artist == "Guest"));
    let descriptor = CompleteSourceDescriptor::Album {
        catalog: Some(reference),
        album_name: "Release".into(),
        album_artist: Some("AC/DC".into()),
        sort: SourceSortDescriptor {
            field: SortField::Album,
            order: SortOrder::Asc,
        },
        visible_music_ids_hint: vec![first.meta.id.clone()],
    };
    assert_eq!(
        store.resolve_complete_source_music_ids(&descriptor).unwrap(),
        vec![first.meta.id.clone(), second.meta.id.clone()]
    );
    assert_eq!(store.get_list_music_ids(&queue.id).unwrap(), old_ids);
    let shared = store
        .public_catalog_album_detail(&GetAlbumTracksQuery {
            object_id: album.object_id.clone(),
            scope: album.scope.clone(),
            limit: 20,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(shared.total, 2);
    let guest = store
        .search_artists("Guest", 0, 20, &ArtistSortField::Name, &SortOrder::Asc)
        .unwrap();
    assert_eq!(guest.total, 2);
    let root_guest = store
        .query_artists("root-a", 0, 20, true, &ArtistSortField::Name, &SortOrder::Asc)
        .unwrap()
        .items
        .into_iter()
        .find(|artist| artist.artist == "Guest")
        .unwrap();
    let artist_page = store
        .catalog_artist_detail(&lianyin_share::structs::query::GetArtistTracksQuery {
            object_id: root_guest.object_id,
            scope: root_guest.scope,
            limit: 1,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(artist_page.total, 2);
    assert!(artist_page.has_more);
    assert_eq!(artist_page.tracks.len(), 1);
    assert_ne!(artist_page.tracks[0].id, other.meta.id);
    assert_eq!(artist_page.related_total, 1);
    assert!(!artist_page.related_has_more);
    assert_eq!(artist_page.albums[0].object_id, album.object_id);
    assert_eq!(artist_page.albums[0].scope.library_id, "root-a");
    assert_eq!(artist_page.albums[0].is_primary_for_artist, Some(false));
    assert_eq!(page.related_total, 2);
    assert!(!page.related_has_more);

    assert!(
        store
            .search_musics("Guest", 0, 20)
            .unwrap()
            .items
            .iter()
            .any(|meta| meta.id == first.meta.id)
    );
}

#[test]
fn catalog_identification_remote_namespaces_and_explicit_adoption_reorganize_without_alias_authority() {
    let (_dir, store) = store();
    let mut input = track("unused", "Track", 1, 1).meta;
    input.id = MusicId::new();
    let make = |meta: MusicMeta| crate::db::RemoteMusicLocalizationInput {
        requested_music_id: meta.id.clone(),
        resolved_music_id: meta.id.clone(),
        meta,
    };
    let a = store
        .localize_remote_music_batch("peer-a", &[make(input.clone())])
        .unwrap()
        .local_music_ids[0]
        .clone();
    let _b = store
        .localize_remote_music_batch("peer-b", &[make(input.clone())])
        .unwrap();
    let albums = store
        .query_albums("", 0, 20, false, &AlbumSortField::Name, &SortOrder::Asc)
        .unwrap();
    assert_eq!(albums.total, 2);
    let scope = CatalogViewScope {
        personal: false,
        has_file: false,
        ..Default::default()
    };
    assert!(
        store
            .catalog_complete_ids(&scope, "release", "", "Release", Some("AC/DC"))
            .is_err()
    );
    let mut incoming = input.clone();
    incoming.album = "Corrected".into();
    let source = lianyin_share::structs::sharing::RemoteSource {
        endpoint_id: "peer-a".into(),
        remote_id: input.id.clone(),
    };
    let mut conn = store.conn.lock().unwrap();
    let tx = conn.transaction().unwrap();
    let preview = super::super::music::adoption::compare_update(
        &tx,
        &a,
        &source,
        &lianyin_share::structs::catalog_metadata::CatalogMetadata {
            meta: incoming,
            ..Default::default()
        },
        &[],
    )
    .unwrap()
    .0
    .unwrap();
    super::super::music::adoption::commit_choice(
        &tx,
        &preview,
        "peer-a",
        lianyin_share::structs::catalog_metadata::MetadataGroup::Release,
        true,
    )
    .unwrap();
    tx.commit().unwrap();
    drop(conn);
    let corrected = store
        .query_albums("", 0, 20, false, &AlbumSortField::Name, &SortOrder::Asc)
        .unwrap();
    assert_eq!(corrected.items.iter().filter(|a| a.album == "Corrected").count(), 1);
    assert_eq!(
        store.get_music_file_detail(&a).unwrap().unwrap().meta.album,
        "Corrected"
    );

    // Reliable IDs connect current adopted spellings, while search eligibility
    // still comes from the member's visible scope, not the object's last name.
    library(&store, "names-a");
    library(&store, "names-b");
    let artist_id = Uuid::now_v7().to_string();
    let release_id = Uuid::now_v7().to_string();
    for (root, name, album) in [
        ("names-a", "Original Artist", "Original Release"),
        ("names-b", "译名艺术家", "译名发行"),
    ] {
        let mut music = track(root, name, 1, 1);
        music.meta.artist = name.into();
        music.meta.artists = vec![name.into()];
        music.meta.artist_credit = ArtistCredit {
            display: name.into(),
            members: vec![ArtistCreditMember {
                name: name.into(),
                identifiers: vec![CatalogIdentifier {
                    kind: CatalogIdentifierKind::Artist,
                    authority: "musicbrainz".into(),
                    value: artist_id.clone(),
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        music.meta.album = album.into();
        music.meta.album_artist = name.into();
        music.meta.release.credit = music.meta.artist_credit.clone();
        music.meta.release.identifiers = vec![CatalogIdentifier {
            kind: CatalogIdentifierKind::Release,
            authority: "musicbrainz".into(),
            value: release_id.clone(),
        }];
        admit(&store, &music);
    }
    let original = store
        .search_artists("Original Artist", 0, 20, &ArtistSortField::Name, &SortOrder::Asc)
        .unwrap();
    let translated = store
        .search_artists("译名艺术家", 0, 20, &ArtistSortField::Name, &SortOrder::Asc)
        .unwrap();
    assert_eq!((original.total, translated.total), (1, 1));
    assert_eq!(original.items[0].object_id, translated.items[0].object_id);
    let original_release = store
        .search_albums("Original Release", 0, 20, &AlbumSortField::Name, &SortOrder::Asc)
        .unwrap();
    let translated_release = store
        .search_albums("译名发行", 0, 20, &AlbumSortField::Name, &SortOrder::Asc)
        .unwrap();
    assert_eq!((original_release.total, translated_release.total), (1, 1));
    assert_eq!(
        original_release.items[0].object_id,
        translated_release.items[0].object_id
    );
    let conn = store.conn.lock().unwrap();
    let scope = CatalogViewScope {
        personal: false,
        library_id: "names-b".into(),
        ..Default::default()
    };
    let hidden_spelling = super::query::artists(
        &conn,
        &scope,
        false,
        Some("Original Artist"),
        None,
        0,
        20,
        &ArtistSortField::Name,
        &SortOrder::Asc,
    )
    .unwrap();
    assert_eq!(hidden_spelling.total, 0);
    assert!(hidden_spelling.items.is_empty());
    let visible_spelling = super::query::artists(
        &conn,
        &scope,
        false,
        Some("译名艺术家"),
        None,
        0,
        20,
        &ArtistSortField::Name,
        &SortOrder::Asc,
    )
    .unwrap();
    assert_eq!(visible_spelling.total, 1);
    assert_eq!(visible_spelling.items[0].object_id, original.items[0].object_id);
    drop(conn);
    // A connection-local source identity remains the same object when a
    // compatible global identifier is independently adopted later.
    let mut source_meta = MusicMeta {
        id: MusicId::new(),
        artist: "Source Artist".into(),
        artists: vec!["Source Artist".into()],
        album: "Source Release".into(),
        album_artist: "Source Artist".into(),
        ..Default::default()
    };
    source_meta.artist_credit.members = vec![ArtistCreditMember {
        name: "Source Artist".into(),
        identifiers: vec![CatalogIdentifier {
            kind: CatalogIdentifierKind::Artist,
            authority: "source".into(),
            value: "artist-s".into(),
        }],
        ..Default::default()
    }];
    source_meta.release.credit = source_meta.artist_credit.clone();
    source_meta.release.identifiers = vec![CatalogIdentifier {
        kind: CatalogIdentifierKind::Release,
        authority: "source".into(),
        value: "release-s".into(),
    }];
    store
        .localize_remote_music_batch("identity-peer", &[make(source_meta.clone())])
        .unwrap();
    let old = store
        .query_albums("", 0, 50, false, &AlbumSortField::Name, &SortOrder::Asc)
        .unwrap()
        .items
        .into_iter()
        .find(|album| album.album == "Source Release")
        .unwrap();
    let old_artist = store
        .catalog_album_detail(&GetAlbumTracksQuery {
            object_id: old.object_id.clone(),
            scope: old.scope.clone(),
            ..Default::default()
        })
        .unwrap()
        .artists
        .into_iter()
        .find(|artist| artist.artist == "Source Artist")
        .unwrap()
        .object_id;
    let source_only = source_meta.clone();
    source_meta.artist_credit.members[0]
        .identifiers
        .push(CatalogIdentifier {
            kind: CatalogIdentifierKind::Artist,
            authority: "musicbrainz".into(),
            value: Uuid::now_v7().to_string(),
        });
    source_meta.release.credit = source_meta.artist_credit.clone();
    source_meta.release.identifiers.push(CatalogIdentifier {
        kind: CatalogIdentifierKind::Release,
        authority: "musicbrainz".into(),
        value: Uuid::now_v7().to_string(),
    });
    let supplemented = store
        .localize_remote_music_batch("identity-peer", &[make(source_meta.clone())])
        .unwrap();
    assert_eq!(supplemented.updated_metas.len(), 1);
    let adopted_id = supplemented.local_music_ids[0].clone();
    let mut later = source_only;
    later.id = MusicId::new();
    store
        .localize_remote_music_batch("identity-peer", &[make(later)])
        .unwrap();
    let current = store
        .catalog_album_detail(&GetAlbumTracksQuery {
            object_id: old.object_id.clone(),
            scope: old.scope.clone(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(current.total, 2);
    assert_eq!(current.album.object_id, old.object_id);
    assert_eq!(
        current
            .artists
            .iter()
            .find(|artist| artist.artist == "Source Artist")
            .unwrap()
            .object_id,
        old_artist
    );
    assert_eq!(
        store
            .query_albums("", 0, 50, false, &AlbumSortField::Name, &SortOrder::Asc)
            .unwrap()
            .items
            .iter()
            .filter(|album| album.album == "Source Release")
            .count(),
        1
    );
    // Explicitly accepting contradictory canonical evidence for one member
    // must not assert equivalence of the old and new MusicBrainz identities.
    let mut canonical_only = source_meta.clone();
    canonical_only.id = MusicId::new();
    canonical_only
        .release
        .identifiers
        .retain(|id| id.authority == "musicbrainz");
    canonical_only.artist_credit.members[0]
        .identifiers
        .retain(|id| id.authority == "musicbrainz");
    canonical_only.release.credit = canonical_only.artist_credit.clone();
    let retained_id = store
        .localize_remote_music_batch("identity-peer", &[make(canonical_only)])
        .unwrap()
        .local_music_ids[0]
        .clone();
    let snapshot = MusicList {
        id: "canonical-conflict-snapshot".into(),
        kind: lianyin_share::structs::music_list::ListKind::Queue,
        ..Default::default()
    };
    let snapshot_ids = vec![adopted_id.clone(), retained_id.clone(), adopted_id.clone()];
    store.create_music_list_tx(&snapshot, &snapshot_ids).unwrap();
    let mut corrected = source_meta.clone();
    for id in &mut corrected.release.identifiers {
        if id.authority == "musicbrainz" {
            id.value = Uuid::now_v7().to_string();
        }
    }
    for id in &mut corrected.artist_credit.members[0].identifiers {
        if id.authority == "musicbrainz" {
            id.value = Uuid::now_v7().to_string();
        }
    }
    corrected.release.credit = corrected.artist_credit.clone();
    {
        use lianyin_share::structs::catalog_metadata::{CatalogMetadata, MetadataGroup};
        let mut conn = store.conn.lock().unwrap();
        let tx = conn.transaction().unwrap();
        let source = lianyin_share::structs::sharing::RemoteSource {
            endpoint_id: "identity-peer".into(),
            remote_id: source_meta.id.clone(),
        };
        for group in [MetadataGroup::Artist, MetadataGroup::Release] {
            let preview = super::super::music::adoption::compare_update(
                &tx,
                &adopted_id,
                &source,
                &CatalogMetadata {
                    meta: corrected.clone(),
                    ..Default::default()
                },
                &[],
            )
            .unwrap()
            .0
            .unwrap();
            super::super::music::adoption::commit_choice(&tx, &preview, "identity-peer", group, true).unwrap();
        }
        tx.commit().unwrap();
    }
    corrected.id = MusicId::new();
    corrected.release.identifiers.retain(|id| id.authority == "musicbrainz");
    corrected.artist_credit.members[0]
        .identifiers
        .retain(|id| id.authority == "musicbrainz");
    corrected.release.credit = corrected.artist_credit.clone();
    let new_id = store
        .localize_remote_music_batch("identity-peer", &[make(corrected)])
        .unwrap()
        .local_music_ids[0]
        .clone();
    let old_members = store
        .catalog_complete_ids(&old.scope, "release", &old.object_id, "", None)
        .unwrap();
    assert!(old_members.contains(&retained_id));
    assert!(!old_members.contains(&adopted_id));
    assert!(!old_members.contains(&new_id));
    let old_artists = store
        .catalog_complete_ids(&old.scope, "artist", &old_artist, "", None)
        .unwrap();
    assert!(old_artists.contains(&retained_id));
    assert!(!old_artists.contains(&adopted_id));
    assert!(!old_artists.contains(&new_id));
    assert_eq!(store.get_list_music_ids(&snapshot.id).unwrap(), snapshot_ids);
}

#[test]
fn catalog_identification_migration_reopen_preserves_manual_values_duplicate_entries_and_pointer() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy.db");
    let id = MusicId::new();
    let entry_a = Uuid::now_v7().to_string();
    let entry_b = Uuid::now_v7().to_string();
    let mut conn = Connection::open(&path).unwrap();
    super::super::migrations().to_version(&mut conn, 8).unwrap();
    conn.execute("INSERT INTO music(id,title,artist,album,album_artist) VALUES (?1,'Manual title','AC/DC','Legacy release','AC/DC')",[&id]).unwrap();
    let sibling = MusicId::new();
    conn.execute("INSERT INTO music(id,title,artist,album,album_artist) VALUES (?1,'Other legacy','AC/DC','Legacy release','AC/DC')",[&sibling]).unwrap();
    conn.execute(
        "INSERT INTO library(id,name) VALUES ('old-copy-root','Existing copy root')",
        [],
    )
    .unwrap();
    conn.execute("INSERT INTO music_resource_instance(id,music_id,local_path,library_id,observed_size) VALUES (?1,?2,'/synthetic/old-copy.flac','old-copy-root',100)", params![Uuid::now_v7().to_string(),id]).unwrap();
    conn.execute("UPDATE music SET artists='[\"AC/DC\",\"Guest\"]' WHERE id=?1", [&id])
        .unwrap();
    conn.execute("INSERT INTO music_metadata_maintenance(music_id,file_maintained,group_policy) VALUES (?1,0,'{\"title\":\"protected\"}')",[&id]).unwrap();
    conn.execute(
        "INSERT INTO music_list(id,kind,name) VALUES ('queue','queue','Existing')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO list_music(entry_id,list_id,music_id,sort_order) VALUES (?1,'queue',?3,0),(?2,'queue',?3,1)",
        params![entry_a, entry_b, id],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO queue_playback_state(queue_id,current_entry_id,last_entry_id) VALUES ('queue',?1,?2)",
        params![entry_b, entry_a],
    )
    .unwrap();
    // Exercise a failed upgrade of a released store before reopening it.
    conn.execute_batch("CREATE TABLE catalog_position_backfill(conflict INTEGER)")
        .unwrap();
    assert!(super::super::migrations().to_latest(&mut conn).is_err());
    assert_eq!(
        conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        8
    );
    conn.execute_batch("DROP TABLE catalog_position_backfill").unwrap();
    drop(conn);
    let store = SqliteStore::new(&path, SecretKey::generate().public()).unwrap();
    let migrated_guest = store.search_musics("Guest", 0, 20).unwrap();
    assert!(
        migrated_guest.items.iter().any(|music| music.id == id),
        "migration publishes complete adopted credits without another write"
    );
    let object = store
        .query_albums("", 0, 20, false, &AlbumSortField::Name, &SortOrder::Asc)
        .unwrap()
        .items
        .remove(0);
    assert_eq!(
        object.track_count, 2,
        "the old catalog retains its limited same-name grouping"
    );
    let mut new_input = track("old-copy-root", "New input", 1, 1);
    new_input.meta.album = "Legacy release".into();
    new_input.meta.artists = vec!["AC/DC".into()];
    new_input.meta.artist_credit = ArtistCredit::default();
    new_input.meta.release = ReleaseEvidence::default();
    admit(&store, &new_input);
    let now = store
        .query_albums("", 0, 20, false, &AlbumSortField::Name, &SortOrder::Asc)
        .unwrap();
    assert_eq!(
        now.total, 2,
        "a resource copy does not prove the legacy adoption source"
    );
    assert_eq!(
        now.items
            .iter()
            .find(|album| album.object_id == object.object_id)
            .unwrap()
            .track_count,
        2
    );
    assert_eq!(store.get_list_music_ids("queue").unwrap(), vec![id.clone(), id.clone()]);
    assert_eq!(
        store.get_music_file_detail(&id).unwrap().unwrap().meta.title,
        "Manual title"
    );
    let conn = store.conn.lock().unwrap();
    assert_eq!(
        conn.query_row(
            "SELECT current_entry_id FROM queue_playback_state WHERE queue_id='queue'",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        entry_b
    );
    drop(conn);
    assert!(store.backfill_positions(1).unwrap());
    assert_eq!(
        release_count(&store).0,
        2,
        "one upgraded member and the newer observation"
    );
    drop(store);
    let reopened = SqliteStore::new(&path, SecretKey::generate().public()).unwrap();
    assert!(!reopened.backfill_positions(1).unwrap());
    assert!(!reopened.backfill_positions(1).unwrap());
    assert_eq!(release_count(&reopened).0, 3);
    assert_eq!(
        reopened.get_list_music_ids("queue").unwrap(),
        vec![id.clone(), id.clone()]
    );
    assert_eq!(
        reopened
            .query_albums("", 0, 20, false, &AlbumSortField::Name, &SortOrder::Asc)
            .unwrap()
            .items
            .into_iter()
            .find(|album| album.track_count == 2)
            .unwrap()
            .object_id,
        object.object_id
    );
}

#[test]
fn catalog_identification_artist_choice_and_unadopted_copy_keep_release_basis() {
    use lianyin_share::structs::catalog_metadata::{CatalogMetadata, MetadataGroup};
    let (_dir, store) = store();
    library(&store, "root-a");
    library(&store, "root-b");
    let mut original = track("root-a", "Original", 1, 1);
    original.meta.album_artist.clear();
    admit(&store, &original);
    let album = store
        .query_albums("root-a", 0, 20, true, &AlbumSortField::Name, &SortOrder::Asc)
        .unwrap()
        .items
        .remove(0);
    let mut replacement = original.meta.clone();
    replacement.artist = "Replacement".into();
    replacement.artists = vec!["Replacement".into()];
    replacement.artist_credit = ArtistCredit {
        display: "Replacement".into(),
        members: vec![ArtistCreditMember {
            name: "Replacement".into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let source = lianyin_share::structs::sharing::RemoteSource {
        endpoint_id: "peer-b".into(),
        remote_id: MusicId::new(),
    };
    {
        let mut conn = store.conn.lock().unwrap();
        let tx = conn.transaction().unwrap();
        let preview = super::super::music::adoption::compare_update(
            &tx,
            &original.meta.id,
            &source,
            &CatalogMetadata {
                meta: replacement,
                ..Default::default()
            },
            &[],
        )
        .unwrap()
        .0
        .unwrap();
        super::super::music::adoption::commit_choice(&tx, &preview, "peer-b", MetadataGroup::Artist, true).unwrap();
        tx.commit().unwrap();
    }
    let mut copy = original.clone();
    copy.private.library_id = Some("root-b".into());
    copy.private.local_path = "/synthetic/root-b/copy.flac".into();
    store
        .observe_local_resource(
            &copy,
            ResourceFileVersion {
                size: 100,
                modified_ns: Some(1),
            },
        )
        .unwrap();
    let unchanged = store
        .query_albums("root-a", 0, 20, true, &AlbumSortField::Name, &SortOrder::Asc)
        .unwrap();
    assert_eq!(unchanged.items[0].object_id, album.object_id);
    let conn = store.conn.lock().unwrap();
    let bases = conn
        .prepare("SELECT group_key,namespace FROM catalog_adopted_basis WHERE music_id=?1 ORDER BY group_key")
        .unwrap()
        .query_map([&original.meta.id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(
        bases,
        vec![
            ("artist".into(), "remote:peer-b".into()),
            ("release".into(), "local:root-a".into())
        ]
    );
}

#[test]
fn catalog_identification_identity_evolution_keeps_scoped_projection_and_release_order() {
    let (_dir, store) = store();
    library(&store, "public");
    let mut private = Library::default();
    private.meta.id = "private".into();
    private.private.shared = false;
    store.create_library(&private).unwrap();
    let a_id = Uuid::now_v7().to_string();
    let b_id = Uuid::now_v7().to_string();
    let member = |name: &str, id: &str| ArtistCreditMember {
        name: name.into(),
        identifiers: vec![CatalogIdentifier {
            kind: CatalogIdentifierKind::Artist,
            authority: "musicbrainz".into(),
            value: id.into(),
        }],
        ..Default::default()
    };
    let mut first = track("public", "First", 1, 1);
    first.meta.artist_credit.members = vec![member("Original A", &a_id), member("Original B", &b_id)];
    first.meta.release.credit = first.meta.artist_credit.clone();
    let mut second = track("public", "Second", 2, 1);
    second.meta.artist_credit = first.meta.artist_credit.clone();
    second.meta.release.credit = first.meta.release.credit.clone();
    admit(&store, &first);
    admit(&store, &second);
    let old_release = store
        .query_albums("public", 0, 20, true, &AlbumSortField::Name, &SortOrder::Asc)
        .unwrap()
        .items
        .remove(0);
    let artist = |name: &str| {
        store
            .search_artists(name, 0, 20, &ArtistSortField::Name, &SortOrder::Asc)
            .unwrap()
            .items
            .remove(0)
            .object_id
    };
    let original_a = artist("Original A");
    let original_b = artist("Original B");
    first.meta.artist_credit.members.swap(0, 1);
    admit(&store, &first);
    assert_eq!(artist("Original A"), original_a);
    assert_eq!(artist("Original B"), original_b);
    for (name, id, object) in [("Original A", &a_id, &original_a), ("Original B", &b_id, &original_b)] {
        let mut later = track("public", name, 0, 0);
        later.meta.album.clear();
        later.meta.album_artist.clear();
        later.meta.artist_credit.members = vec![member(name, id)];
        admit(&store, &later);
        let page = store
            .catalog_artist_detail(&lianyin_share::structs::query::GetArtistTracksQuery {
                object_id: object.clone(),
                ..Default::default()
            })
            .unwrap();
        assert!(page.tracks.iter().any(|track| track.id == later.meta.id));
        assert_eq!(artist(name), *object);
    }
    let queue = MusicList {
        id: Uuid::now_v7().to_string(),
        name: "Existing sequence".into(),
        ..Default::default()
    };
    let snapshot = vec![second.meta.id.clone(), first.meta.id.clone(), second.meta.id.clone()];
    store.create_music_list_tx(&queue, &snapshot).unwrap();
    let release_id = Uuid::now_v7().to_string();
    let identifier = CatalogIdentifier {
        kind: CatalogIdentifierKind::Release,
        authority: "musicbrainz".into(),
        value: release_id,
    };
    first.meta.album = "Z Public release".into();
    first.meta.release.identifiers = vec![identifier.clone()];
    first.meta.release.version = "Public edition".into();
    admit(&store, &first);
    assert!(
        store
            .catalog_album_detail(&GetAlbumTracksQuery {
                object_id: old_release.object_id.clone(),
                ..Default::default()
            })
            .is_err()
    );
    second.meta.album = "A Public release".into();
    second.meta.release.identifiers = vec![identifier.clone()];
    second.meta.release.version = "Public edition".into();
    admit(&store, &second);
    let mut secret = track("private", "Secret track", 1, 0);
    secret.meta.artist_credit.members = vec![member("Private spelling", &a_id)];
    secret.meta.release.credit = secret.meta.artist_credit.clone();
    secret.meta.album = "Secret release".into();
    secret.meta.album_artist = "Private credit".into();
    secret.meta.release.identifiers = vec![identifier];
    secret.meta.release.version = "Secret edition".into();
    secret.meta.release.track_total = Some(999);
    admit(&store, &secret);
    let page = store
        .public_catalog_album_detail(&GetAlbumTracksQuery {
            object_id: old_release.object_id.clone(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        page.tracks.iter().map(|m| m.id.clone()).collect::<Vec<_>>(),
        vec![first.meta.id.clone(), second.meta.id.clone()]
    );
    assert!(page.album.album.ends_with("Public release"));
    assert_eq!(page.album.album_artist, "AC/DC");
    assert_eq!(page.album.version, "Public edition");
    assert_eq!(page.album.expected_tracks, Some(8));
    assert!(page.artists.iter().all(|artist| artist.artist != "Private spelling"));
    assert_eq!(
        store
            .search_public_shared_albums("Secret release", 0, 20, &AlbumSortField::Name, &SortOrder::Asc)
            .unwrap()
            .total,
        0
    );
    assert_eq!(
        store
            .search_public_shared_artists("Private spelling", 0, 20, &ArtistSortField::Name, &SortOrder::Asc)
            .unwrap()
            .total,
        0
    );
    let descriptor = CompleteSourceDescriptor::Album {
        catalog: Some(CatalogObjectRef {
            object_id: old_release.object_id,
            scope: CatalogViewScope {
                personal: false,
                library_id: "public".into(),
                ..Default::default()
            },
        }),
        album_name: "Release".into(),
        album_artist: Some("AC/DC".into()),
        sort: SourceSortDescriptor {
            field: SortField::Album,
            order: SortOrder::Asc,
        },
        visible_music_ids_hint: vec![],
    };
    assert_eq!(
        store.resolve_complete_source_music_ids(&descriptor).unwrap(),
        vec![first.meta.id, second.meta.id]
    );
    assert_eq!(store.get_list_music_ids(&queue.id).unwrap(), snapshot);
    // Same artist and same display title, distinct reliable releases. Correcting
    // only the release ID merges their ordering groups between remote pages.
    library(&store, "paged");
    let mut page_first = track("paged", "Page first", 1, 2);
    page_first.meta.artist_credit.members = vec![member("Original A", &a_id)];
    page_first.meta.release.credit = page_first.meta.artist_credit.clone();
    page_first.meta.release.identifiers = vec![CatalogIdentifier {
        kind: CatalogIdentifierKind::Release,
        authority: "musicbrainz".into(),
        value: Uuid::now_v7().to_string(),
    }];
    let mut page_second = track("paged", "Page second", 1, 1);
    page_second.meta.artist_credit = page_first.meta.artist_credit.clone();
    page_second.meta.release.credit = page_first.meta.release.credit.clone();
    page_second.meta.release.identifiers = vec![CatalogIdentifier {
        kind: CatalogIdentifierKind::Release,
        authority: "musicbrainz".into(),
        value: Uuid::now_v7().to_string(),
    }];
    admit(&store, &page_first);
    admit(&store, &page_second);
    let window = lianyin_share::structs::query::GetArtistTracksQuery {
        object_id: original_a.clone(),
        scope: CatalogViewScope {
            personal: false,
            library_id: "paged".into(),
            ..Default::default()
        },
        limit: 1,
        ..Default::default()
    };
    let initial_window = store.catalog_artist_detail(&window).unwrap();
    if initial_window.tracks[0].id == page_second.meta.id {
        std::mem::swap(&mut page_first, &mut page_second);
    }
    // Use observed release grouping, independent of generated object ID order.
    page_first.meta.track_number = 2;
    page_second.meta.track_number = 1;
    admit(&store, &page_first);
    admit(&store, &page_second);
    let before = store.catalog_artist_detail(&window).unwrap();
    assert_eq!(before.total, 2);
    assert!(before.has_more);
    assert_eq!(before.tracks[0].id, page_first.meta.id);
    page_first.meta.release.identifiers = page_second.meta.release.identifiers.clone();
    admit(&store, &page_first);
    let after = store.catalog_artist_detail(&window).unwrap();
    assert_eq!(after.tracks[0].id, page_second.meta.id);
    assert_ne!(
        before.revision, after.revision,
        "a changed ordered stream invalidates the previous page"
    );
    let next = store
        .catalog_artist_detail(&lianyin_share::structs::query::GetArtistTracksQuery { offset: 1, ..window })
        .unwrap();
    assert_eq!(next.tracks[0].id, page_first.meta.id);
    assert_eq!(next.revision, after.revision);
    assert_eq!(store.get_list_music_ids(&queue.id).unwrap(), snapshot);
    // Minimal existing-object cycle: the real reference resolver must terminate
    // with an error. Roll back the injected invalid graph before leaving.
    let mut conn = store.conn.lock().unwrap();
    let tx = conn.transaction().unwrap();
    tx.execute(
        "INSERT INTO catalog_object_successor(previous_id,successor_id) VALUES (?1,?2),(?2,?1)",
        params![original_a, original_b],
    )
    .unwrap();
    assert!(super::resolve(&tx, &original_a, "artist", false).is_err());
    tx.rollback().unwrap();
}

#[test]
fn catalog_related_pages_reach_501_scoped_releases_and_resolve_last_object() {
    // T1: real admission -> scoped detail pages -> typed final detail, without media bytes.
    let (_dir, store) = store();
    library(&store, "related");
    let mut last_music = None;
    for index in 0..501 {
        let mut music = track("related", &format!("Track {index:03}"), 1, 1);
        music.meta.album = format!("Release {index:03}");
        admit(&store, &music);
        last_music = Some(music);
    }
    let artist = store
        .query_artists("related", 0, 10, true, &ArtistSortField::Name, &SortOrder::Asc)
        .unwrap()
        .items
        .into_iter()
        .find(|artist| artist.artist == "AC/DC")
        .unwrap();
    let mut ids = Vec::new();
    let mut revision = None;
    let mut last = None;
    for (offset, count, has_more) in [(0, 200, true), (200, 200, true), (400, 101, false)] {
        let page = store
            .public_catalog_artist_detail(&lianyin_share::structs::query::GetArtistTracksQuery {
                object_id: artist.object_id.clone(),
                scope: CatalogViewScope {
                    personal: false,
                    library_id: "related".into(),
                    has_file: false,
                    ..Default::default()
                },
                limit: 1,
                related_offset: offset,
                related_limit: 200,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(page.related_total, 501);
        assert_eq!(page.albums.len(), count);
        assert_eq!(page.related_has_more, has_more);
        if let Some(revision) = &revision {
            assert_eq!(revision, &page.related_revision);
        }
        revision = Some(page.related_revision);
        for album in page.albums {
            assert_eq!(album.scope.library_id, "related");
            ids.push(album.object_id.clone());
            last = Some(album);
        }
    }
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 501);
    let last = last.unwrap();
    let detail = store
        .public_catalog_album_detail(&GetAlbumTracksQuery {
            object_id: last.object_id.clone(),
            scope: last.scope,
            limit: 1,
            related_limit: 200,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(detail.album.object_id, last.object_id);
    assert_eq!(detail.tracks[0].title, "Track 500");
    // Related identity/order changes invalidate the independently paged strip.
    let mut music = last_music.unwrap();
    music.meta.album = "Renamed release".into();
    admit(&store, &music);
    let changed = store
        .public_catalog_artist_detail(&lianyin_share::structs::query::GetArtistTracksQuery {
            object_id: artist.object_id,
            scope: CatalogViewScope {
                personal: false,
                library_id: "related".into(),
                has_file: false,
                ..Default::default()
            },
            limit: 1,
            related_limit: 1,
            ..Default::default()
        })
        .unwrap();
    assert_ne!(Some(changed.related_revision), revision);
}

#[test]
fn catalog_pages_keep_full_release_statistics_and_artist_order_outside_track_intersection() {
    // T1: real admission/query owners; a participation page must use the whole
    // visible release's representative, not just the guest's intersecting track.
    let (_dir, store) = store();
    library(&store, "scope");
    let release_id = Uuid::now_v7().to_string();
    let mut principal = track("scope", "Principal", 1, 1);
    let mut guest = track("scope", "Guest appearance", 1, 2);
    let mut middle = track("scope", "Middle release", 1, 1);
    for (index, music) in [&mut principal, &mut middle, &mut guest].into_iter().enumerate() {
        music.meta.id = Uuid::from_u128(index as u128 + 1).into();
        music.meta.duration_ms = 180_000;
        let artist = if index == 0 { "Band" } else { "Guest" };
        music.meta.artist = artist.into();
        music.meta.artists = vec![artist.into()];
        music.meta.artist_credit.members = vec![ArtistCreditMember {
            name: artist.into(),
            ..Default::default()
        }];
        music.meta.album_artist = "Band".into();
        music.meta.release.credit.members = vec![ArtistCreditMember {
            name: "Band".into(),
            ..Default::default()
        }];
        music.meta.release.identifiers = vec![CatalogIdentifier {
            kind: CatalogIdentifierKind::Release,
            authority: "musicbrainz".into(),
            value: if index == 1 {
                Uuid::now_v7().to_string()
            } else {
                release_id.clone()
            },
        }];
        music.meta.album = match index {
            0 => "A representative",
            1 => "M release",
            _ => "Z guest spelling",
        }
        .into();
        admit(&store, music);
    }
    let artist = store
        .query_artists("scope", 0, 1, true, &ArtistSortField::TrackCount, &SortOrder::Desc)
        .unwrap();
    assert_eq!(artist.total, 2);
    assert!(artist.has_more);
    assert_eq!(artist.items[0].artist, "Band");
    assert_eq!(artist.items[0].preview_album.as_deref(), Some("A representative"));
    assert_eq!(
        artist.items[0].track_count, 3,
        "track and release credit roles are deduplicated"
    );
    let guest_object = store
        .query_artists("scope", 0, 20, true, &ArtistSortField::Name, &SortOrder::Asc)
        .unwrap()
        .items
        .into_iter()
        .find(|a| a.artist == "Guest")
        .unwrap();
    assert_eq!(guest_object.album_count, 2, "participation counts match detail albums");
    let query = lianyin_share::structs::query::GetArtistTracksQuery {
        object_id: guest_object.object_id,
        scope: CatalogViewScope {
            personal: false,
            library_id: "scope".into(),
            has_file: true,
            ..Default::default()
        },
        limit: 1,
        related_limit: 1,
        ..Default::default()
    };
    let first = store.catalog_artist_detail(&query).unwrap();
    assert_eq!(first.total, 2);
    assert_eq!(first.related_total, 2);
    assert_eq!(first.tracks[0].id, guest.meta.id);
    assert_eq!(first.albums[0].album, "A representative");
    assert_eq!(first.albums[0].track_count, 2);
    assert_eq!(
        first.albums[0].total_duration_ms,
        u64::from(principal.meta.duration_ms + guest.meta.duration_ms)
    );
    let next = store
        .catalog_artist_detail(&lianyin_share::structs::query::GetArtistTracksQuery { offset: 1, ..query })
        .unwrap();
    assert_eq!(next.tracks[0].id, middle.meta.id);
    assert_eq!(first.revision, next.revision);
    let albums = store
        .query_albums("scope", 0, 1, true, &AlbumSortField::TrackCount, &SortOrder::Desc)
        .unwrap();
    assert_eq!(albums.total, 2);
    assert_eq!(albums.items[0].album, "A representative");
    assert_eq!(albums.items[0].track_count, 2);
    let past_end = store
        .query_albums("scope", 2, 1, true, &AlbumSortField::TrackCount, &SortOrder::Desc)
        .unwrap();
    assert!(past_end.items.is_empty() && !past_end.has_more);
    assert_eq!(past_end.total, 2);
}

fn release_input(meta: MusicMeta, byte: u8) -> crate::db::RemoteMusicLocalizationInput {
    use lianyin_share::structs::resource::FileContentKey;
    let key = FileContentKey::from_blake3_hex(blake3::hash(&[byte]).to_hex().as_str()).unwrap();
    crate::db::RemoteMusicLocalizationInput {
        requested_music_id: meta.id.clone(),
        resolved_music_id: meta.id.clone(),
        meta: MusicMeta {
            content_key: Some(key),
            ..meta
        },
    }
}

fn release_count(store: &SqliteStore) -> (u32, u32) {
    let conn = store.conn.lock().unwrap();
    conn.query_row(
        "SELECT COUNT(*), COUNT(DISTINCT position_id) FROM catalog_position_member",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .unwrap()
}

fn solo(peer: &str, title: &str, number: u32) -> MusicMeta {
    let mut meta = track(peer, title, 3, number).meta;
    meta.duration_ms = 123_000;
    meta.artists.truncate(1);
    meta.artist_credit.members.truncate(1);
    meta.artist_credit.display = meta.artist.clone();
    meta.artist_credit.members[0].identifiers.push(CatalogIdentifier {
        kind: CatalogIdentifierKind::Artist,
        authority: "source".into(),
        value: format!("{peer}-singer"),
    });
    meta.release.identifiers.push(CatalogIdentifier {
        kind: CatalogIdentifierKind::Release,
        authority: "source".into(),
        value: format!("{peer}-album"),
    });
    meta.release.disc_total = Some(1); // Broken totals must not discard the actual disc/track.
    meta.release.track_total = Some(1);
    meta
}

fn directory_counts(store: &SqliteStore) -> (u64, u64) {
    let albums = store
        .query_albums("", 0, 20, false, &AlbumSortField::Name, &SortOrder::Asc)
        .unwrap();
    let artists = store
        .query_artists("", 0, 20, false, &ArtistSortField::Name, &SortOrder::Asc)
        .unwrap();
    (albums.total, artists.total)
}

#[test]
fn catalog_identification_matching_copies_share_one_credit_in_either_order() {
    let mut old = solo("a", "Common", 3);
    old.artist_credit = Default::default();
    let current = solo("b", "Common", 3);
    let enc = solo("c", "Common", 3);
    for reverse in [false, true] {
        let (_dir, store) = store();
        let mut pair = [
            ("a", release_input(old.clone(), 1)),
            ("b", release_input(current.clone(), 1)),
        ];
        if reverse {
            pair.reverse();
        }
        for (peer, input) in &pair {
            store
                .localize_remote_music_batch(peer, std::slice::from_ref(input))
                .unwrap();
        }
        assert_eq!(release_count(&store), (2, 1));
        assert_eq!(directory_counts(&store), (1, 1));
        let extra = [release_input(enc.clone(), 2)];
        store.localize_remote_music_batch("c", &extra).unwrap();
        assert_eq!(release_count(&store), (3, 1));
        assert_eq!(directory_counts(&store), (1, 1));
        let _ = store.take_position_updates().unwrap();
        store.localize_remote_music_batch("c", &extra).unwrap();
        assert!(store.take_position_updates().unwrap().is_empty());
        let conn = store.conn.lock().unwrap();
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM catalog_edition_index", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM catalog_position_member WHERE json_extract(evidence,'$.disc_total')=1",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            3
        );
        drop(conn);

        // A publisher can keep the provider id alongside its directory id.
        // Reordering the pair cannot hide a conflicting provider release.
        let pair = [4, 5].map(|n| {
            let mut meta = solo("relay", "Forwarded", 6);
            meta.release.identifiers.push(CatalogIdentifier {
                kind: CatalogIdentifierKind::Release,
                authority: "external:library".into(),
                value: format!("release-{n}"),
            });
            if reverse {
                meta.release.identifiers.reverse();
            }
            release_input(meta, n)
        });
        store.localize_remote_music_batch("relay", &pair).unwrap();
        assert_eq!(release_count(&store), (5, 3));
    }
}

#[test]
fn catalog_identification_spelling_keeps_the_adopted_ensemble() {
    let (_dir, store) = store();
    let mut song = track("duo", "Duet", 1, 1).meta;
    song.duration_ms = 120_000;
    song.artist = song.artist_credit.display.clone();
    let mut alias = song.clone();
    alias.id = MusicId::new();
    alias.title = "DUET".into();
    store
        .localize_remote_music_batch("duo", &[release_input(song.clone(), 1)])
        .unwrap();
    let id = store
        .localize_remote_music_batch("alias", &[release_input(alias, 1)])
        .unwrap()
        .local_music_ids
        .remove(0);
    let member = store
        .conn
        .lock()
        .unwrap()
        .query_row("SELECT id FROM catalog_position_member WHERE issuer='alias'", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap();
    subscribed_reference(&store, "duets", &id, Some(member));
    let visible = store.search_musics_scoped("DUET", 0, 2, Some("duets")).unwrap();
    assert_eq!(visible.items[0].artist_credit.members, song.artist_credit.members);
    assert_eq!(directory_counts(&store), (1, 2));
}

#[test]
fn catalog_identification_credit_roles_resolve_independently() {
    let (_dir, store) = store();
    for (peer, byte) in [("a", 1), ("b", 2)] {
        let mut song = solo(peer, "Namesakes", 1);
        song.release.credit = song.artist_credit.clone();
        song.release.credit.members[0].identifiers[0].value = format!("{peer}-producer");
        store
            .localize_remote_music_batch(peer, &[release_input(song, byte)])
            .unwrap();
    }
    // Each role has two corresponding observations, but the same publisher
    // explicitly identifies two different people with this name.
    assert_eq!(directory_counts(&store), (1, 2));
}

fn two_singers(store: &SqliteStore) {
    for (peer, byte) in [("a", 1), ("b", 3)] {
        let common = solo(peer, "Common", 3);
        let mut other = solo(peer, peer, byte as u32 + 4);
        other.release.identifiers[0].value = format!("{peer}-other");
        other.album = format!("Other {peer}");
        store
            .localize_remote_music_batch(peer, &[release_input(common, byte), release_input(other, byte + 1)])
            .unwrap();
    }
}

#[test]
fn catalog_scope_position_solo_does_not_mix_the_rest_of_two_discographies() {
    let (_dir, store) = store();
    two_singers(&store);
    let artists = store
        .query_artists("", 0, 20, false, &ArtistSortField::Name, &SortOrder::Asc)
        .unwrap();
    let mut works = BTreeSet::new();
    for artist in artists.items {
        let detail = store
            .catalog_artist_detail(&lianyin_share::structs::query::GetArtistTracksQuery {
                object_id: artist.object_id.clone(),
                scope: artist.scope.clone(),
                ..Default::default()
            })
            .unwrap();
        let all = store
            .catalog_complete_refs(&artist.scope, "artist", &artist.object_id, "", None)
            .unwrap();
        assert_eq!(
            detail.tracks.iter().map(|m| &m.id).collect::<Vec<_>>(),
            all.iter().map(|r| &r.music_id).collect::<Vec<_>>()
        );
        let own = detail
            .tracks
            .iter()
            .filter(|m| m.title != "Common")
            .map(|m| m.title.clone())
            .collect::<Vec<_>>();
        assert_eq!(own.len(), 1);
        works.extend(own);
    }
    assert_eq!(works, BTreeSet::from(["a".to_owned(), "b".to_owned()]));
    let albums = store
        .query_albums("", 0, 20, false, &AlbumSortField::Name, &SortOrder::Asc)
        .unwrap();
    assert!(albums.items.iter().all(|a| a.expected_tracks.is_none()));

    // Share just the observation whose solo credit moved locally. The
    // original artist remains addressable in this library, without the
    // other artist's catalogue or our private grouping decision.
    let (file, member, original) = store
        .conn
        .lock()
        .unwrap()
        .query_row(
            "SELECT x.music_id,p.id,x.source_id FROM catalog_credit_origin x
           JOIN catalog_position_member p ON p.music_id=x.music_id WHERE x.role='track' LIMIT 1",
            [],
            |r| Ok((r.get::<_, MusicId>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)),
        )
        .unwrap();
    subscribed_reference(&store, "granted", &file, Some(member));
    store
        .conn
        .lock()
        .unwrap()
        .execute("UPDATE library SET shared=1 WHERE id='granted'", [])
        .unwrap();
    let published = store
        .public_catalog_artist_detail(&lianyin_share::structs::query::GetArtistTracksQuery {
            object_id: original.clone(),
            scope: CatalogViewScope {
                library_id: "granted".into(),
                personal: false,
                has_file: false,
                ..Default::default()
            },
            ..Default::default()
        })
        .unwrap();
    assert_eq!(published.tracks.len(), 1);
    assert_eq!(published.tracks[0].id, file);
    assert!(
        published.tracks[0].artist_credit.members[0]
            .identifiers
            .iter()
            .any(|id| id.authority == "source" && id.value == original)
    );
}

#[test]
fn catalog_identification_overlap_connects_releases_without_linking_other_songs_by_name() {
    let (_dir, store) = store();
    two_singers(&store);
    assert_eq!(directory_counts(&store), (3, 2));
    let artists = store
        .query_artists("", 0, 20, false, &ArtistSortField::Name, &SortOrder::Asc)
        .unwrap();
    assert_eq!(artists.items.iter().map(|a| a.track_count).sum::<u32>(), 3);

    // A second, different song on each side shares the confirmed release.
    for (peer, slot) in [("a", 4), ("b", 5)] {
        let extra = solo(peer, &format!("track {slot}"), slot);
        store
            .localize_remote_music_batch(peer, &[release_input(extra, slot as u8 + 10)])
            .unwrap();
    }
    let albums = store
        .query_albums("", 0, 20, false, &AlbumSortField::Name, &SortOrder::Asc)
        .unwrap();
    assert_eq!(albums.total, 3);
    assert_eq!(
        albums.items.iter().find(|a| a.album == "Release").unwrap().track_count,
        3
    );
    // A real conflict at one of the other slots invalidates just this overlap.
    let conflict = solo("b", "Different", 4);
    let conflicting = store
        .localize_remote_music_batch("b", &[release_input(conflict, 25)])
        .unwrap()
        .local_music_ids;
    assert_eq!(directory_counts(&store).0, 4);
    store.delete_music_by_ids(&[conflicting[0].to_string()]).unwrap();
    assert_eq!(directory_counts(&store).0, 3);

    // Correcting a conflicting alternate has the same effect as removing
    // it. Neither its main description nor its new release belongs to A/B.
    let mut primary = solo("shelf", "Archive", 1);
    primary.album = "Archive".into();
    store
        .localize_remote_music_batch("shelf", &[release_input(primary, 26)])
        .unwrap();
    let mut conflict = solo("b", "Different", 4);
    let count = || {
        store
            .query_albums("", 0, 20, false, &AlbumSortField::Name, &SortOrder::Asc)
            .unwrap()
            .items
            .into_iter()
            .filter(|a| a.album == "Release")
            .count()
    };
    store
        .localize_remote_music_batch("b", &[release_input(conflict.clone(), 26)])
        .unwrap();
    assert_eq!(count(), 2);
    conflict.album = "Compilation".into();
    conflict.release.identifiers[0].value = "compilation".into();
    store
        .localize_remote_music_batch("b", &[release_input(conflict, 26)])
        .unwrap();
    assert_eq!(count(), 1);
}

#[test]
fn catalog_identification_completed_028_resumes_credit_repair_without_replaying_observations() {
    use lianyin_share::structs::resource::ResourceSourceBasis;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("completed.db");
    let media = dir.path().join("kept.flac");
    std::fs::write(&media, b"old song").unwrap();
    let mut conn = Connection::open(&path).unwrap();
    super::super::migrations().to_version(&mut conn, 28).unwrap();
    let common = solo("a", "Common", 3);
    let mut other = solo("old", "Independent", 5);
    other.release.credit = other.artist_credit.clone();
    for (n, meta) in [(1, &common), (3, &other)] {
        conn.execute("INSERT INTO music(id,title,artist,album,album_artist,disc_number,track_number,duration_ms) VALUES(?1,?2,?3,?4,?3,3,?5,123000)",
            params![meta.id, meta.title, meta.artist, meta.album, meta.track_number]).unwrap();
        write_evidence(&conn, meta).unwrap();
        for group in ["artist", "release"] {
            install_basis(&conn, meta, "remote:a", group).unwrap();
            attach_credits(&conn, meta, "remote:a", group, "[]", None).unwrap();
        }
        conn.execute("INSERT INTO catalog_position_member(id,issuer,original_id,reference_id,music_id,evidence,revision,position_id)
            VALUES (?1,'a',?2,?2,?2,?3,9,?1)", params![n,meta.id,serde_json::to_string(&ResourceSourceBasis::from_meta(meta)).unwrap()]).unwrap();
    }
    conn.execute(
        "INSERT INTO file_content_identity VALUES ('blake3',?1,?2)",
        params![blake3::hash(b"old song").to_hex().as_str(), common.id],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO catalog_position_member(id,issuer,original_id,reference_id,music_id,evidence,revision,position_id)
        VALUES (2,'b',?1,?2,?2,?3,11,2)",
        params![
            MusicId::new(),
            common.id,
            serde_json::to_string(&ResourceSourceBasis::from_meta(&solo("b", "Common", 3))).unwrap()
        ],
    )
    .unwrap();
    // The second file keeps both real editions. In 028 its alternate
    // was indexed under the adopted (a) namespace even though b supplied it.
    let mut second = solo("b", "Independent", 8);
    second.album = "Compilation".into();
    second.release.identifiers[0].value = "compilation".into();
    conn.execute(
        "INSERT INTO catalog_position_member(id,issuer,original_id,reference_id,music_id,evidence,revision,position_id)
        VALUES (4,'a',?1,?2,?2,?3,7,4)",
        params![
            second.id,
            other.id,
            serde_json::to_string(&ResourceSourceBasis::from_meta(&second)).unwrap()
        ],
    )
    .unwrap();
    let instance = Uuid::now_v7().to_string();
    conn.execute(
        "INSERT INTO music_resource_instance(id,music_id,local_path,observed_size,content_algorithm,content_digest)
        SELECT ?1,music_id,?2,8,algorithm,digest FROM file_content_identity WHERE music_id=?3",
        params![instance, media.to_str().unwrap(), common.id],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO catalog_position_local(instance_id,member_id) VALUES(?1,1)",
        [&instance],
    )
    .unwrap();
    conn.execute_batch(
        "UPDATE catalog_position_member SET manual_anchor=3 WHERE id=3;
        DELETE FROM catalog_position_backfill;
        INSERT INTO music_list(id,kind,name) VALUES ('q','queue','Existing');",
    )
    .unwrap();
    let entry = Uuid::now_v7().to_string();
    conn.execute(
        "INSERT INTO list_music(entry_id,list_id,music_id,sort_order,position_member_id) VALUES(?1,'q',?2,0,2)",
        params![entry, common.id],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO queue_playback_state(queue_id,current_entry_id) VALUES('q',?1)",
        [&entry],
    )
    .unwrap();
    let tx = conn.transaction().unwrap();
    migrate_editions(&tx).unwrap();
    tx.execute("UPDATE catalog_position_member SET issuer='b' WHERE id=4", [])
        .unwrap();
    tx.commit().unwrap();
    drop(conn);
    let key = SecretKey::generate().public();
    let store = SqliteStore::new(&path, key).unwrap();
    assert_eq!(release_count(&store), (4, 4));
    assert!(store.backfill_positions(1).unwrap());
    assert_eq!(release_count(&store), (4, 3));
    assert_eq!(store.take_position_updates().unwrap(), [common.id.clone()]);
    drop(store);
    let reopened = SqliteStore::new(&path, key).unwrap();
    assert!(!reopened.backfill_positions(1).unwrap());
    assert_eq!(reopened.take_position_updates().unwrap(), [other.id.clone()]);
    assert!(!reopened.backfill_positions(1).unwrap());
    assert!(reopened.take_position_updates().unwrap().is_empty());
    let conn = reopened.conn.lock().unwrap();
    assert_eq!(
        conn.query_row(
            "SELECT current_entry_id FROM queue_playback_state WHERE queue_id='q'",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        entry
    );
    assert_eq!(
        conn.query_row("SELECT position_member_id FROM list_music WHERE list_id='q'", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        2
    );
    assert_eq!(
        conn.query_row(
            "SELECT count(*) FROM catalog_position_member WHERE (id=3 AND manual_anchor=3) OR (id=2 AND revision=11)",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        2
    );
    assert_eq!(
        conn.query_row("SELECT count(*) FROM catalog_edition_index", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        conn.query_row(
            "SELECT k.namespace FROM catalog_source_credit c JOIN catalog_object_key k
        ON k.object_id=c.source_id WHERE c.edition_id=4 AND k.kind='release'",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "remote:b"
    );
    assert_eq!(
        conn.query_row("SELECT title FROM music WHERE id=?1", [&other.id], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "Independent"
    );
    assert_eq!(
        conn.query_row(
            "SELECT music_id FROM music_resource_instance WHERE id=?1",
            [&instance],
            |r| r.get::<_, MusicId>(0)
        )
        .unwrap(),
        common.id
    );
    assert_eq!(std::fs::read(media).unwrap(), b"old song");
    assert!(
        conn.prepare("PRAGMA foreign_key_check")
            .unwrap()
            .query([])
            .unwrap()
            .next()
            .unwrap()
            .is_none()
    );
}

#[test]
fn catalog_identification_retains_both_releases_before_alias_adoption() {
    let mut first = track("original", "Song", 1, 3).meta;
    first.duration_ms = 123_000;
    let mut second = first.clone();
    second.album = "Compilation".into();
    second.track_number = 7;
    let mut original = release_input(first, 1);
    original.requested_music_id = MusicId::new();
    let batch = [original, release_input(second, 1)];

    for size in [1, 2] {
        let (dir, store) = store();
        let mut ids = Vec::new();
        for page in batch.chunks(size) {
            ids.extend(
                store
                    .localize_remote_music_batch("peer-a", page)
                    .unwrap()
                    .local_music_ids,
            );
        }
        assert_eq!(ids[0], ids[1]);
        assert_eq!(release_count(&store), (2, 2));
        assert_eq!(store.take_position_updates().unwrap(), vec![ids[0].clone()]);
        let owner = store.auth_public_key;
        drop(store);
        let store = SqliteStore::new(&dir.path().join("catalog.db"), owner).unwrap();
        for input in &batch {
            let (_, facts) = store
                .acquisition_source(
                    &ids[0],
                    Some(("peer-a", &input.requested_music_id)),
                    &lianyin_share::structs::resource::ResourceReadConstraint {
                        content_key: input.meta.content_key.clone(),
                        ..Default::default()
                    },
                )
                .unwrap();
            let basis = facts.basis.expect("selected original retained");
            assert_eq!(basis.track_number, input.meta.track_number);
            assert_eq!(basis.origin.unwrap().entry, input.requested_music_id);
        }

        store.localize_remote_music_batch("peer-a", &batch).unwrap();
        assert_eq!(release_count(&store), (2, 2));
        assert!(store.take_position_updates().unwrap().is_empty());
    }
}

#[test]
fn catalog_identification_unique_tags_cross_libraries_but_do_not_bridge_conflicts() {
    let (_dir, store) = store();
    let mut mp3 = track("one", "Song", 1, 3).meta;
    mp3.duration_ms = 123_000;
    mp3.quality = "mp3".into();
    let mut flac = mp3.clone();
    flac.id = MusicId::new();
    flac.quality = "flac".into();
    let a = store
        .localize_remote_music_batch("one", &[release_input(mp3.clone(), 1)])
        .unwrap();
    assert_eq!(store.take_position_updates().unwrap(), a.local_music_ids);
    let b = store
        .localize_remote_music_batch("two", &[release_input(flac.clone(), 2)])
        .unwrap();
    assert_ne!(a.local_music_ids, b.local_music_ids);
    assert_eq!(release_count(&store), (2, 1));
    let renewed: std::collections::BTreeSet<_> = store.take_position_updates().unwrap().into_iter().collect();
    assert_eq!(
        renewed,
        [a.local_music_ids[0].clone(), b.local_music_ids[0].clone()].into()
    );

    for (meta, issuer, byte) in [(&mut mp3, "one", 1), (&mut flac, "two", 2)] {
        meta.release.identifiers.push(CatalogIdentifier {
            kind: CatalogIdentifierKind::Recording,
            authority: "musicbrainz".into(),
            value: Uuid::now_v7().to_string(),
        });
        store
            .localize_remote_music_batch(issuer, &[release_input(meta.clone(), byte)])
            .unwrap();
    }
    let mut third = track("three", "Song", 1, 3).meta;
    third.duration_ms = 123_000;
    store
        .localize_remote_music_batch("three", &[release_input(third.clone(), 3)])
        .unwrap();
    assert_eq!(
        release_count(&store),
        (3, 3),
        "ambiguous recording cannot bridge two recordings"
    );
    third.track_number = 0;
    third.id = MusicId::new();
    let mut other = third.clone();
    other.id = MusicId::new();
    store
        .localize_remote_music_batch("three", &[release_input(third, 4), release_input(other, 5)])
        .unwrap();
    assert_eq!(release_count(&store), (5, 5), "no inferred track number");

    // A trusted release track can supply a missing number, never override
    // an explicit edition conflict.
    let mut left = track("four", "Unnumbered", 0, 0).meta;
    left.release.identifiers.push(CatalogIdentifier {
        kind: CatalogIdentifierKind::ReleaseTrack,
        authority: "MusicBrainz".into(),
        value: Uuid::now_v7().to_string(),
    });
    let mut right = left.clone();
    right.id = MusicId::new();
    store
        .localize_remote_music_batch(
            "four",
            &[release_input(left.clone(), 6), release_input(right.clone(), 7)],
        )
        .unwrap();
    assert_eq!(release_count(&store), (7, 6));
    left.release.version = "Original".into();
    right.release.version = "Remaster".into();
    store
        .localize_remote_music_batch("four", &[release_input(left, 6), release_input(right, 7)])
        .unwrap();
    assert_eq!(release_count(&store), (7, 7));
}

#[test]
fn catalog_identification_partial_tags_cannot_separate_a_confirmed_release_track() {
    let (_dir, store) = store();
    let mut complete = track("source", "Song", 1, 3).meta;
    complete.duration_ms = 123_000;
    let mut tags_only = complete.clone();
    tags_only.id = MusicId::new();
    complete.release.identifiers.push(CatalogIdentifier {
        kind: CatalogIdentifierKind::ReleaseTrack,
        authority: "musicbrainz".into(),
        value: Uuid::now_v7().to_string(),
    });
    let mut sparse = complete.clone();
    sparse.id = MusicId::new();
    sparse.track_number = 0;
    store
        .localize_remote_music_batch("catalog", &[release_input(complete, 1), release_input(sparse, 2)])
        .unwrap();
    assert_eq!(release_count(&store), (2, 1));
    store
        .localize_remote_music_batch("other", &[release_input(tags_only, 3)])
        .unwrap();
    assert_eq!(
        release_count(&store),
        (3, 1),
        "the complete tags have one compatible release"
    );
}

#[test]
fn catalog_correction_split_survives_observation_and_a_third_ambiguous_file() {
    use lianyin_share::structs::invoke::{
        CatalogEditOutcome::{Applied, Stale},
        CorrectCatalogPositionInvoke::{Merge, Split},
        MusicFileDetailTarget,
    };
    let (dir, store) = store();
    let mut base = track("original", "Song", 1, 3).meta;
    base.duration_ms = 123_000;
    base.release.identifiers.push(CatalogIdentifier {
        kind: CatalogIdentifierKind::ReleaseTrack,
        authority: "musicbrainz".into(),
        value: Uuid::now_v7().to_string(),
    });
    // All copies identify the same release track. Only the split side has
    // complete tags, which cannot disambiguate a subsequent full copy.
    let mut other = base.clone();
    other.id = MusicId::new();
    other.track_number = 0;
    let mut retained = other.clone();
    retained.id = MusicId::new();
    let existing = [
        release_input(base.clone(), 1),
        release_input(other, 2),
        release_input(retained, 4),
    ];
    let ids = store
        .localize_remote_music_batch("first", &existing)
        .unwrap()
        .local_music_ids;
    let read = |store: &SqliteStore, index: usize| {
        let detail = store
            .get_music_resource_detail(&MusicFileDetailTarget::Music(ids[index].clone()))
            .unwrap()
            .unwrap();
        assert_eq!(detail.positions.len(), 1);
        detail.positions.into_iter().next().unwrap()
    };
    let entries = read(&store, 0).entries;
    assert_eq!(entries.len(), 3);
    let source = entries.iter().find(|entry| entry.music_id == ids[0]).unwrap();
    let split = Split {
        source: source.selection.clone(),
    };
    assert_eq!(store.correct_catalog_position(split.clone()).unwrap(), Applied);
    assert_eq!(store.correct_catalog_position(split).unwrap(), Stale);
    let peers = read(&store, 1).entries;
    assert_eq!(peers.len(), 2);
    assert!(
        ids[1..].iter().all(|id| peers.iter().any(|e| e.music_id == *id)),
        "only the selected member leaves"
    );
    let key = store.auth_public_key;
    drop(store);
    let store = SqliteStore::new(&dir.path().join("catalog.db"), key).unwrap();
    store.localize_remote_music_batch("first", &existing).unwrap();
    base.id = MusicId::new();
    store
        .localize_remote_music_batch("third", &[release_input(base.clone(), 3)])
        .unwrap();
    assert_eq!(release_count(&store), (4, 3));
    let source = read(&store, 0).entries[0].selection.clone();
    let target = read(&store, 1).entries[0].selection.clone();
    base.id = MusicId::new();
    store
        .localize_remote_music_batch("second path", &[release_input(base, 2)])
        .unwrap();
    assert_eq!(release_count(&store), (5, 3));
    // The source is still current but the target acquired another observation.
    assert_eq!(
        store
            .correct_catalog_position(Merge {
                source: source.clone(),
                target
            })
            .unwrap(),
        Stale
    );
    let target = read(&store, 1).entries[0].selection.clone();
    assert_eq!(
        store.correct_catalog_position(Merge { source, target }).unwrap(),
        Applied
    );
    assert_eq!(release_count(&store), (5, 1));
}

#[test]
fn catalog_scope_position_pages_and_search_count_tracks_before_limits() {
    let (_dir, store) = store();
    let mut input = (0..128u8)
        .map(|n| {
            let mut meta = track("catalog", &format!("Song {:03}", n / 2), 1, 3).meta;
            meta.duration_ms = 123_000;
            meta.quality = if n % 2 == 0 { "MP3" } else { "FLAC" }.into();
            release_input(meta, n)
        })
        .collect::<Vec<_>>();
    for batch in input.chunks(32) {
        store.localize_remote_music_batch("catalog", batch).unwrap();
    }
    store.take_position_updates().unwrap();
    let page = |cursor: Option<&lianyin_share::structs::query::MusicCursor>| {
        store
            .query_library_musics(
                "",
                cursor,
                16,
                &SortField::Title,
                &SortOrder::Asc,
                false,
                cursor.is_none(),
            )
            .unwrap()
    };
    let t = std::time::Instant::now();
    let first = page(None);
    let first_us = t.elapsed().as_micros();
    let mut next = first.next_cursor.clone();
    let mut titles = first.items.iter().map(|m| m.title.clone()).collect::<Vec<_>>();
    let mut last_us = 0;
    while let Some(cursor) = next.take() {
        let t = std::time::Instant::now();
        let more = page(Some(&cursor));
        last_us = t.elapsed().as_micros();
        next = more.next_cursor;
        titles.extend(more.items.into_iter().map(|m| m.title));
    }
    let all = store
        .query_ordered_music_ids_for_library_scope("", false, &SortField::Title, &SortOrder::Asc, false)
        .unwrap();
    let results = store.search_musics("Song", 0, 16).unwrap();
    input[0].meta.release.version = "Live".into();
    let t = std::time::Instant::now();
    store.localize_remote_music_batch("catalog", &input[..1]).unwrap();
    let change_us = t.elapsed().as_micros();
    let changed = store.take_position_updates().unwrap();
    eprintln!(
        "catalog_scope_position first_us={first_us} last_us={last_us} total={} rows={} single_change_us={change_us} affected={}",
        first.total,
        titles.len(),
        changed.len()
    );
    assert_eq!(first.total, 64);
    assert_eq!(titles, (0..64).map(|n| format!("Song {n:03}")).collect::<Vec<_>>());
    assert_eq!(all.len(), 64);
    assert_eq!(results.total, 64);
    assert_eq!(
        results
            .items
            .iter()
            .map(|m| &m.title)
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        16
    );
    assert_eq!(changed.len(), 2);
    assert_eq!(page(None).total, 65);
}

#[test]
fn catalog_scope_position_library_size_counts_both_files_after_recalculation() {
    use lianyin_share::structs::invoke::ParentFilter;
    let (_dir, store) = store();
    library(&store, "managed");
    let mut song = track("managed", "Title", 1, 1);
    song.meta.duration_ms = 123_000;
    let stats = || {
        let summary = store
            .get_list_library(Some(vec!["managed".into()]), &ParentFilter::Any)
            .unwrap()
            .remove(0)
            .stats;
        let page = store
            .query_library_musics("managed", None, 10, &SortField::Title, &SortOrder::Asc, false, true)
            .unwrap();
        (summary.music_count, summary.total_size, page.total, page.items.len())
    };
    for (format, size) in [("flac", 100), ("mp3", 200)] {
        song.meta.id = MusicId::new();
        song.meta.quality = format.into();
        song.private.local_path = format!("/synthetic/managed/Title.{format}");
        admit(&store, &song);
        assert_eq!(stats(), (1, size, 1, 1));
    }
    SqliteStore::refresh_library_total_size(&store.conn.lock().unwrap(), "managed").unwrap();
    assert_eq!(stats(), (1, 200, 1, 1));
}

// Install the persisted result of an inventory. Old snapshots have a
// file reference but no catalog_position_library row.
fn subscribed_reference(store: &SqliteStore, name: &str, id: &MusicId, member: Option<i64>) {
    use lianyin_share::structs::sharing::{ContentSource, SharedContentMode, SubscriptionState};
    let mut library = Library::empty(name.into());
    library.meta.name = name.into();
    library.meta.path = format!("remote://{name}/music");
    library.private.source = Some(ContentSource {
        origin_endpoint_id: name.into(),
        origin_id: "music".into(),
        mode: SharedContentMode::Favorited,
        subscription_state: SubscriptionState::Subscribed,
        ..Default::default()
    });
    store.create_library(&library).unwrap();
    let conn = store.conn.lock().unwrap();
    conn.execute("INSERT INTO catalog_library_member VALUES(?1,?2)", params![name, id])
        .unwrap();
    if let Some(member) = member {
        conn.execute(
            "INSERT INTO catalog_position_library VALUES(?1,?2,?3)",
            params![name, id, member],
        )
        .unwrap();
    }
}

#[test]
fn catalog_scope_position_personal_membership_follows_the_last_relationship() {
    use lianyin_share::structs::music_list::{ListKind, SourceType};
    let (_dir, store) = store();
    let song = release_input(track("remote", "One", 1, 1).meta, 12);
    let id = store
        .localize_remote_music_batch("peer", std::slice::from_ref(&song))
        .unwrap()
        .local_music_ids
        .remove(0);
    let personal = || {
        store
            .query_library_musics(
                "",
                None,
                10,
                &SortField::Title,
                &SortOrder::Asc,
                crate::db::CatalogRange::Personal,
                true,
            )
            .unwrap()
            .total
    };
    for (name, kind) in [
        ("user", ListKind::Collection),
        ("liked", ListKind::Collection),
        ("queue", ListKind::Queue),
    ] {
        store
            .create_music_list(&MusicList {
                id: name.into(),
                kind,
                name: name.into(),
                source_type: SourceType::Explicit,
                ..Default::default()
            })
            .unwrap();
    }
    let pending = MusicId::new();
    store
        .list_music_append("queue", &[id.clone(), pending.clone()])
        .unwrap();
    assert_eq!(store.get_list_entries("queue").unwrap()[1].1, pending);
    assert_eq!(personal(), 0);
    store.list_music_append("user", &[id.clone(), id.clone()]).unwrap();
    assert_eq!(personal(), 1);
    store.set_music_liked("liked", &id, true).unwrap();
    store.delete_music_list("user").unwrap();
    assert_eq!(personal(), 1);
    store.set_music_liked("liked", &id, false).unwrap();
    assert_eq!(personal(), 0);
    assert_eq!(store.search_musics("One", 0, 10).unwrap().total, 1);

    // One pre-position subscription and two observations of the same bytes.
    store.localize_remote_music_batch("second", &[song]).unwrap();
    assert_eq!(release_count(&store), (2, 1));
    let old = MusicId::new();
    let member = {
        let conn = store.conn.lock().unwrap();
        conn.execute("INSERT INTO music(id) VALUES(?1)", [&old]).unwrap();
        conn.execute(
            "INSERT INTO music_identity_redirect VALUES(?1,?2,'content')",
            params![old, id],
        )
        .unwrap();
        conn.query_row(
            "SELECT id FROM catalog_position_member WHERE issuer='second'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    };
    subscribed_reference(&store, "old", &old, None);
    subscribed_reference(&store, "recent", &id, Some(member));
    assert_eq!(personal(), 1);
    assert_eq!(store.search_musics("One", 0, 10).unwrap().total, 1);
    for root in ["old", "recent"] {
        let page = store
            .query_library_musics(root, None, 5, &SortField::Title, &SortOrder::Asc, false, true)
            .unwrap();
        assert_eq!(page.total, 1);
        assert_eq!(page.items[0].selection.is_some(), root == "recent");
    }
    store
        .conn
        .lock()
        .unwrap()
        .execute("DELETE FROM catalog_library_member WHERE library_id='recent'", [])
        .unwrap();
    assert_eq!(personal(), 1);
    assert!(store.playback_position(&old, None).unwrap().is_some());
    store.set_music_liked("liked", &id, true).unwrap();
    // A different observation in the same group can confirm removal, but
    // cannot supply a publisher identity for liking the old reference again.
    use lianyin_share::structs::invoke::{GetMusicLikeStateReturn, SetMusicLikedReturn};
    let GetMusicLikeStateReturn::Available(current) = store.get_music_like_state("liked", &old).unwrap() else {
        panic!("missing group favorite")
    };
    let removed = store
        .set_selected_liked("liked", &old, false, current.selection.as_ref())
        .unwrap();
    let SetMusicLikedReturn::Applied { state, changed: true } = removed.outcome else {
        panic!("unable to remove group favorite")
    };
    assert!(state.selection.is_none());
    store
        .set_selected_liked("liked", &old, true, state.selection.as_ref())
        .unwrap();
    assert!(
        store
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT position_member_id IS NULL FROM list_music WHERE list_id='liked'",
                [],
                |r| r.get::<_, bool>(0)
            )
            .unwrap()
    );
    assert!(
        store.get_all_playlist_tracks("liked").unwrap()[0]
            .music
            .selection
            .is_none()
    );
    store
        .conn
        .lock()
        .unwrap()
        .execute("DELETE FROM catalog_library_member WHERE library_id='old'", [])
        .unwrap();
    assert_eq!(personal(), 1);
}

#[test]
fn catalog_scope_position_both_publishers_can_reach_the_same_second_edition() {
    let (_dir, store) = store();
    let first = solo("a", "Private", 1);
    let mut second = solo("b", "Alternate", 4);
    second.album = "Compilation".into();
    let mut copy = second.clone();
    copy.id = MusicId::new();
    copy.title = "ALTERNATE".into();
    copy.album = "COMPILATION".into();
    copy.artist = "ac/dc".into();
    copy.album_artist = copy.artist.clone();
    copy.artists = vec![copy.artist.clone()];
    copy.artist_credit.members[0].name = copy.artist.clone();
    copy.artist_credit.display = copy.artist.clone();
    let mut list_members = Vec::new();
    for (peer, meta) in [("a", first), ("b", second), ("c", copy)] {
        let id = store
            .localize_remote_music_batch(peer, &[release_input(meta, 1)])
            .unwrap()
            .local_music_ids
            .remove(0);
        let member = store
            .conn
            .lock()
            .unwrap()
            .query_row("SELECT id FROM catalog_position_member WHERE issuer=?1", [peer], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap();
        subscribed_reference(&store, peer, &id, Some(member));
        list_members.push(member);
    }
    let library = "c";
    store
        .conn
        .lock()
        .unwrap()
        .execute("UPDATE library SET shared=1 WHERE id=?1", [library])
        .unwrap();
    for page in [
        store.search_musics_scoped("Alternate", 0, 1, Some(library)).unwrap(),
        store
            .search_musics_exact_scoped("Alternate", 0, 1, &SortField::Title, &SortOrder::Asc, Some(library))
            .unwrap(),
        store
            .catalog_page(
                &lianyin_share::structs::query::GetLibraryMusicsQuery {
                    library_id: library.into(),
                    personal: false,
                    cursor: None,
                    limit: 1,
                    sort_by: SortField::Title,
                    sort_order: SortOrder::Asc,
                    has_file: false,
                    include_total: true,
                },
                "Alternate",
            )
            .unwrap(),
    ] {
        assert_eq!(page.total, 1);
        assert_eq!(page.items[0].album, "COMPILATION");
        assert_eq!(page.items[0].selection.as_ref().unwrap().member_id, list_members[2]);
    }
    let albums = store
        .query_albums(library, 0, 10, false, &AlbumSortField::Name, &SortOrder::Asc)
        .unwrap();
    assert_eq!(albums.total, 1);
    let album = &albums.items[0];
    assert_eq!(album.album, "COMPILATION");
    let queue = store
        .catalog_complete_refs(&album.scope, "release", &album.object_id, "", None)
        .unwrap();
    assert_eq!(queue[0].member_id, Some(list_members[2]));
    store
        .conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE music_metadata_maintenance SET title_is_fallback=1 WHERE music_id=?1",
            [&queue[0].music_id],
        )
        .unwrap();
    let public = store
        .query_public_shared_library_musics(library, None, 1, &SortField::Title, &SortOrder::Asc, false, true)
        .unwrap();
    assert_eq!(public.items[0].album, "COMPILATION");
    assert_eq!(public.items[0].title, "ALTERNATE");
    assert_eq!(public.items[0].position_sources.as_ref().unwrap().len(), 1);
    assert!(public.items[0].selection.is_none());
    let exact = store
        .get_public_exact_music_scopes(&[public.items[0].id.clone()])
        .unwrap();
    assert_eq!(exact[0].catalog_metadata.meta.album, "COMPILATION");
    assert_eq!(exact[0].catalog_metadata.meta.title, "ALTERNATE");
    assert_eq!(
        exact[0].catalog_metadata.meta.release.identifiers,
        public.items[0].release.identifiers
    );
    assert_eq!(
        exact[0].catalog_metadata.meta.position_sources,
        public.items[0].position_sources
    );
    assert!(exact[0].catalog_metadata.meta.selection.is_none());
    assert_eq!(store.search_public_shared_musics("Private", 0, 5).unwrap().total, 0);
    // B and C share one spelling index. Preserve both grants on the
    // single matching file, including when one of the grants is withdrawn.
    let mut both_revision = None;
    for shared in [true, false] {
        store
            .conn
            .lock()
            .unwrap()
            .execute("UPDATE library SET shared=?1 WHERE id='b'", [shared])
            .unwrap();
        let count = if shared { 2 } else { 1 };
        let page = store.search_public_shared_musics("Alternate", 0, 1).unwrap();
        assert_eq!(page.total, 1);
        assert!(!page.has_more);
        assert_eq!(page.items[0].position_sources.as_ref().unwrap().len(), count);
        let albums = store
            .search_public_shared_albums("Compilation", 0, 1, &AlbumSortField::Name, &SortOrder::Asc)
            .unwrap();
        assert_eq!(albums.total, 1);
        let release = &albums.items[0];
        assert_eq!(release.track_count, 1);
        let detail = store
            .public_catalog_album_detail(&GetAlbumTracksQuery {
                object_id: release.object_id.clone(),
                scope: release.scope.clone(),
                limit: 1,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(detail.total, 1);
        assert_eq!(detail.tracks[0].position_sources.as_ref().unwrap().len(), count);
        if shared {
            both_revision = Some(detail.revision);
        } else {
            assert_ne!(both_revision.as_ref(), Some(&detail.revision));
            assert_eq!(release.album, "COMPILATION");
            assert_eq!(release.album_artist, "ac/dc");
            assert_eq!(detail.artists[0].artist, "ac/dc");
            assert_eq!(detail.artists[0].preview_album.as_deref(), Some("COMPILATION"));
        }
    }
    for range in [rows::CatalogRange::All, rows::CatalogRange::Personal] {
        let songs = store
            .library_tracks("", false, &SortField::Album, &SortOrder::Asc, range, "")
            .unwrap();
        assert_eq!(songs.len(), 2);
        assert_eq!(songs[0].member_id, Some(list_members[1]));
    }
}

#[test]
fn catalog_scope_position_one_file_can_select_two_releases() {
    let (_dir, store) = store();
    let mut a = track("original", "Song", 1, 3).meta;
    a.duration_ms = 123_000;
    let mut b = a.clone();
    b.id = MusicId::new();
    b.album = "Compilation".into();
    b.artist = "Other".into();
    b.artists = vec![b.artist.clone()];
    b.artist_credit = Default::default();
    b.track_number = 7;
    let ids = store
        .localize_remote_music_batch(
            &SecretKey::generate().public().to_string(),
            &[release_input(a, 1), release_input(b, 1)],
        )
        .unwrap()
        .local_music_ids;
    assert_eq!(ids[0], ids[1]);
    let page = store
        .query_library_musics("", None, 1, &SortField::Title, &SortOrder::Asc, false, true)
        .unwrap();
    assert_eq!(page.total, 2);
    let second = store
        .query_library_musics(
            "",
            page.next_cursor.as_ref(),
            1,
            &SortField::Title,
            &SortOrder::Asc,
            false,
            false,
        )
        .unwrap();
    assert_eq!(second.items.len(), 1);
    assert!(!second.has_more);
    let both = [&page.items[0], &second.items[0]];
    let a = both.into_iter().find(|row| row.album == "Release").unwrap();
    let b = both.into_iter().find(|row| row.album == "Compilation").unwrap();
    assert_eq!(b.artists, ["Other"]);
    for (name, row) in [("first", a), ("second", b)] {
        subscribed_reference(&store, name, &row.id, row.selection.as_ref().map(|s| s.member_id));
    }
    assert_eq!(
        store
            .query_library_musics(
                "",
                None,
                10,
                &SortField::Title,
                &SortOrder::Asc,
                rows::CatalogRange::Personal,
                true
            )
            .unwrap()
            .total,
        2
    );
    let matched = store.search_musics("Compilation", 0, 10).unwrap();
    assert_eq!(matched.total, 1);
    assert_eq!(matched.items[0].selection, b.selection);
    let albums = store
        .query_albums("", 0, 10, false, &AlbumSortField::Name, &SortOrder::Asc)
        .unwrap();
    assert_eq!(
        albums
            .items
            .iter()
            .map(|album| album.album.as_str())
            .collect::<BTreeSet<_>>(),
        BTreeSet::from(["Release", "Compilation"])
    );
    let mut middle = track("other", "Independent", 1, 2).meta;
    middle.album = "Middle".into();
    store
        .localize_remote_music_batch("peer", &[release_input(middle, 2)])
        .unwrap();
    for (order, expected) in [
        (SortOrder::Asc, ["Compilation", "Middle", "Release"]),
        (SortOrder::Desc, ["Release", "Middle", "Compilation"]),
    ] {
        let mut cursor = None;
        for album in expected {
            let next = store
                .query_library_musics("", cursor.as_ref(), 1, &SortField::Album, &order, false, false)
                .unwrap();
            assert_eq!(next.items[0].album, album);
            cursor = next.next_cursor;
        }
        assert!(cursor.is_none());
    }
    let auth = store.auth_public_key;
    let likes = format!("{auth}:Favorites");
    for name in [likes.as_str(), "mix"] {
        store
            .create_music_list(&MusicList {
                id: name.into(),
                name: name.into(),
                kind: lianyin_share::structs::music_list::ListKind::Collection,
                source_type: lianyin_share::structs::music_list::SourceType::Explicit,
                shared: name == "mix",
                ..Default::default()
            })
            .unwrap();
    }
    for selected in [a, b, a] {
        store
            .append_musiclist_entry_tx("mix", &selected.id, &likes, selected.selection.as_ref())
            .unwrap();
        store
            .set_selected_liked(&likes, &selected.id, true, selected.selection.as_ref())
            .unwrap();
    }
    let sorted = store
        .query_playlist_tracks_for_sort(&likes, &SortField::Album, &SortOrder::Asc)
        .unwrap();
    assert_eq!(
        sorted.iter().map(|e| e.music.album.as_str()).collect::<Vec<_>>(),
        ["Compilation", "Release"]
    );
    let super::super::music_list::SharedMusiclistRead::Available { tracks, .. } =
        store.read_shared_musiclist("mix", None).unwrap()
    else {
        panic!("shared list not readable")
    };
    assert_ne!(tracks[0].origin, tracks[1].origin);
    assert_eq!(tracks[0].origin, tracks[2].origin);
    drop(store);
    let store = SqliteStore::new(&_dir.path().join("catalog.db"), auth).unwrap();
    let mix = store.get_music_list("mix").unwrap().unwrap();
    let expected = ["Release", "Compilation", "Release"];
    let check_order = || {
        let list = store.get_all_playlist_tracks("mix").unwrap();
        assert_eq!(
            list.iter().map(|item| item.music.album.as_str()).collect::<Vec<_>>(),
            expected
        );
    };
    check_order();
    store
        .store_snapshot(
            &mix,
            &tracks.into_iter().map(|t| (a.id.clone(), t.origin)).collect::<Vec<_>>(),
        )
        .unwrap();
    check_order();
    let entries = store.read_list_submission_entries("mix").unwrap();
    assert_eq!(
        entries
            .iter()
            .map(|(_, track)| track.local_member_id)
            .collect::<Vec<_>>(),
        [a, b, a].map(|m| m.selection.as_ref().map(|s| s.member_id))
    );
    {
        use lianyin_share::structs::{music_list::ListKind, zone_control::ZoneQueueSubmission};
        let mut content = ZoneQueueSubmission {
            summaries: vec![],
            entries: entries.iter().map(|(_, entry)| entry.clone()).collect(),
        };
        let queue = MusicList {
            id: "copies".into(),
            kind: ListKind::Queue,
            ..mix.clone()
        };
        let check_queue = |db: &SqliteStore, content: &ZoneQueueSubmission| {
            db.install_queue_snapshot(&queue, content).unwrap();
            let snapshot = db.query_queue_tracks_snapshot(&queue.id, 0, 4).unwrap();
            assert_eq!(
                snapshot
                    .items
                    .iter()
                    .map(|t| t.music.album.as_str())
                    .collect::<Vec<_>>(),
                expected
            );
        };
        check_queue(&store, &content);
        // A fresh host must bind by the granted original rather than the
        // sender's database keys. The same file occupies all three slots.
        let row = store
            .read_zone_queue_source_music(std::slice::from_ref(&a.id))
            .unwrap()
            .pop()
            .unwrap();
        for entry in &mut content.entries {
            entry.origin = Some(row.origins[&entry.local_member_id.unwrap()].clone());
        }
        let mut received: ZoneQueueSubmission = serde_json::from_slice(&serde_json::to_vec(&content).unwrap()).unwrap();
        let receiver = SqliteStore::new(&_dir.path().join("host.db"), SecretKey::generate().public()).unwrap();
        let inputs = [crate::db::RemoteMusicLocalizationInput {
            requested_music_id: row.requested_music_id,
            resolved_music_id: row.meta.id.clone(),
            meta: row.meta,
        }];
        let localized = receiver
            .localize_queue_submission_summaries(&auth.to_string(), &inputs, &mut received.entries)
            .unwrap();
        for entry in &mut received.entries {
            entry.music_id = localized.local_music_ids[0].clone();
        }
        check_queue(&receiver, &received);
    }
    store
        .set_selected_liked(&likes, &a.id, false, a.selection.as_ref())
        .unwrap();
    let remaining = store.get_all_playlist_tracks(&likes).unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].music.selection, b.selection);
    // Same file IDs and count. Only the original edition order changes.
    let before = store.get_musiclist_revision("mix").unwrap().unwrap();
    store
        .move_musiclist_entry_tx(
            "mix",
            &entries[1].0,
            &lianyin_share::structs::playlist_order::PlaylistMoveTarget::Head,
            &likes,
        )
        .unwrap();
    let after = store.get_musiclist_revision("mix").unwrap().unwrap();
    assert_ne!(before.revision_id, after.revision_id);

    // An old, unresolved reference is a real extra row only while it exists.
    // Learning its original later must not broaden an open menu's removal.
    use lianyin_share::structs::invoke::{GetMusicLikeStateReturn, MusicLikeUnavailableReason, SetMusicLikedReturn};
    let old = MusicId::new();
    {
        let conn = store.conn.lock().unwrap();
        let original = MusicMeta {
            id: old.clone(),
            title: "Historic".into(),
            ..Default::default()
        };
        conn.execute(
            "INSERT INTO music(id,title) VALUES(?1,?2)",
            params![old, original.title],
        )
        .unwrap();
        super::super::search_index::refresh_adopted_text(&conn, &original).unwrap();
        conn.execute(
            "INSERT INTO music_identity_redirect VALUES(?1,?2,'content')",
            params![old, a.id],
        )
        .unwrap();
    }
    store.list_music_append(&likes, &[old.clone(), old.clone()]).unwrap();
    let state = || {
        let GetMusicLikeStateReturn::Available(state) = store.get_music_like_state(&likes, &old).unwrap() else {
            panic!("missing old favorite")
        };
        state
    };
    let before = state();
    assert!(before.is_liked && before.selection.is_none());
    let GetMusicLikeStateReturn::Available(before_b) =
        store.selected_like_state(&likes, &b.id, b.selection.as_ref()).unwrap()
    else {
        panic!("missing confirmed favorite")
    };
    assert!(before_b.is_liked && before_b.selection.is_some());
    assert!(store.playback_position(&old, None).unwrap().is_none());
    for (range, expected) in [(rows::CatalogRange::All, 4), (rows::CatalogRange::Personal, 3)] {
        let page = store
            .query_library_musics("", None, 10, &SortField::Title, &SortOrder::Asc, range, true)
            .unwrap();
        assert_eq!(page.total, expected);
        assert_eq!(
            page.items
                .iter()
                .filter(|m| m.id == old || m.id == a.id && m.selection.is_none())
                .count(),
            1
        );
    }
    let albums = store
        .query_albums("", 0, 10, false, &AlbumSortField::Name, &SortOrder::Asc)
        .unwrap();
    assert_eq!(albums.items.len(), 3); // Original, Compilation and Independent's Middle
    // An unassigned favorite remains a song row. It is not another track
    // on the primary release or in the primary artist's discography.
    let personal = rows::CatalogRange::Personal;
    let releases = store
        .query_albums("", 0, 10, personal, &AlbumSortField::Name, &SortOrder::Asc)
        .unwrap();
    let first = releases.items.iter().find(|r| r.album == "Release").unwrap();
    let guest = store
        .query_artists("", 0, 10, personal, &ArtistSortField::Name, &SortOrder::Asc)
        .unwrap()
        .items
        .into_iter()
        .find(|artist| artist.artist == "Guest")
        .unwrap();
    let whole = store
        .catalog_complete_refs(&first.scope, "release", &first.object_id, "", None)
        .unwrap();
    assert_eq!((first.track_count, guest.track_count, whole.len()), (1, 1, 1));
    for found in [
        store.search_musics("Historic", 0, 5).unwrap(),
        store
            .search_musics_exact("Historic", 0, 5, &SortField::Title, &SortOrder::Asc)
            .unwrap(),
    ] {
        assert_eq!(found.total, 1);
        assert!(found.items[0].selection.is_none());
    }
    let queue = store
        .library_tracks("", false, &SortField::Title, &SortOrder::Asc, false, "Historic")
        .unwrap();
    assert_eq!(queue.len(), 1);
    assert_eq!(queue[0].music_id, old);
    assert_eq!(queue[0].member_id, None);
    store
        .conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE catalog_position_member SET reference_id=?1 WHERE id=?2",
            params![old, b.selection.as_ref().unwrap().member_id],
        )
        .unwrap();
    // The old subscription has no stored member. Its original now identifies
    // the second release, including when matched through the old title.
    subscribed_reference(&store, "old", &old, None);
    let library = store
        .query_library_musics("old", None, 5, &SortField::Title, &SortOrder::Asc, false, true)
        .unwrap();
    let playable = store
        .library_tracks("old", false, &SortField::Title, &SortOrder::Asc, false, "")
        .unwrap();
    let member = b.selection.as_ref().unwrap().member_id;
    assert_eq!(playable[0].member_id, Some(member));
    for result in [
        library,
        store.search_musics_scoped("Compilation", 0, 5, Some("old")).unwrap(),
        store.search_musics("Historic", 0, 5).unwrap(),
        store
            .search_musics_exact_scoped("Historic", 0, 5, &SortField::Title, &SortOrder::Asc, Some("old"))
            .unwrap(),
    ] {
        assert_eq!(result.total, 1);
        assert_eq!(result.items[0].album, "Compilation");
        assert_eq!(result.items[0].selection.as_ref().unwrap().member_id, member);
    }
    for (id, target) in [(&old, &before), (&b.id, &before_b)] {
        let rejected = store
            .set_selected_liked(&likes, id, false, target.selection.as_ref())
            .unwrap();
        assert_eq!(
            rejected.outcome,
            SetMusicLikedReturn::Rejected(MusicLikeUnavailableReason::SelectionChanged)
        );
        assert!(rejected.publication_meta.is_none());
    }
    assert_eq!(store.get_list_entry_ids(&likes).unwrap().len(), 3);
    let current = state();
    assert_eq!(
        current.selection.as_ref().unwrap().member_id,
        b.selection.as_ref().unwrap().member_id
    );
    store
        .set_selected_liked(&likes, &old, false, current.selection.as_ref())
        .unwrap();
    assert!(store.get_list_entry_ids(&likes).unwrap().is_empty());
}
