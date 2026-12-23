//! T1: the qualification and deletion contract is entirely one SQLite owner.
//! Persisted protection/redirect fixtures use raw SQL only where there is no
//! public manual-policy editor; actual cleanup and retained-list APIs are real.
use crate::db::AppDb;
use lianyin_share::structs::{
    invoke::CleanupCatalogInvoke,
    library::Library,
    music::{Music, MusicId},
    music_list::{ListKind, MusicList, SourceType},
    sharing::{ContentSource, SharedContentMode},
};
use rusqlite::params;
fn music(name: &str) -> Music {
    let mut music = Music::default();
    music.meta.id = MusicId::new();
    music.meta.title = name.into();
    music
}
#[test]
fn catalog_cleanup_identity_group_protection_and_hidden_mirror_release() {
    let directory = tempfile::tempdir().unwrap();
    let db = AppDb::new_for_test(directory.path()).unwrap();
    let names = [
        "root",
        "alias",
        "current",
        "liked",
        "playlist",
        "manual empty",
        "retained missing",
        "subscription",
        "external",
        "unkept",
        "mirror",
    ];
    let songs: Vec<_> = names.into_iter().map(music).collect();
    db.batch_insert_music(songs.clone()).unwrap();
    let id = |index: usize| songs[index].meta.id.clone();
    let queue = MusicList {
        id: "retained".into(),
        ..Default::default()
    };
    db.create_music_list_tx(&queue, &[id(2), id(1), id(1)]).unwrap();
    let entries = db.get_list_entry_ids(&queue.id).unwrap();
    db.set_music_liked(&id(3), true).unwrap();
    let playlist = MusicList {
        id: "playlist".into(),
        kind: ListKind::Collection,
        source_type: SourceType::Explicit,
        is_visible: false,
        ..Default::default()
    };
    db.create_music_list_tx(&playlist, &[id(4)]).unwrap();
    let mirror = MusicList {
        id: "mirror".into(),
        source_type: SourceType::RemoteLibraryBrowseMirror,
        ..Default::default()
    };
    db.create_music_list_tx(&mirror, &[id(10)]).unwrap();
    let mut subscription = Library::empty("subscription".into());
    subscription.private.source = Some(ContentSource {
        mode: SharedContentMode::Favorited,
        auto_update: false,
        ..Default::default()
    });
    db.create_library(&subscription).unwrap();
    db.create_library(&Library::empty("external".into())).unwrap();
    {
        let conn = db.sqlite.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO music_identity_redirect(previous_id,effective_id,basis) VALUES(?1,?2,'content')",
            params![id(1), id(0)],
        )
        .unwrap();
        conn.execute("INSERT INTO music_metadata_maintenance(music_id,file_maintained,group_policy,title_is_fallback) VALUES(?1,0,'{\"genre\":\"protected\"}',0) ON CONFLICT(music_id) DO UPDATE SET group_policy=excluded.group_policy",[id(5)]).unwrap();
        conn.execute("INSERT INTO music_resource_instance(id,music_id,local_path,observed_size,availability,retention) VALUES(?1,?2,?3,0,'missing','solidified')",params![uuid::Uuid::now_v7().to_string(),id(6),directory.path().join("missing.wav").to_string_lossy()]).unwrap();
        conn.execute(
            "INSERT INTO catalog_library_member(library_id,music_id) VALUES('subscription',?1)",
            [id(7)],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO external_source_root(library_id,kind) VALUES('external','web_dav')",
            [],
        )
        .unwrap();
        conn.execute("INSERT INTO external_resource_instance(id,root_id,native_id,music_id,version,available) VALUES(?1,'external','track',?2,'version',0)",params![uuid::Uuid::now_v7().to_string(),id(8)]).unwrap();
    }
    let first = db
        .cleanup_catalog(&CleanupCatalogInvoke {
            library_id: None,
            limit: 1,
        })
        .unwrap();
    assert_eq!(first.deleted, 1);
    assert_eq!(first.skipped, 8);
    assert!(first.has_more);
    let second = db
        .cleanup_catalog(&CleanupCatalogInvoke {
            library_id: None,
            limit: 50,
        })
        .unwrap();
    assert_eq!(second.deleted, 1);
    assert!(!second.has_more);
    for song in &songs[..9] {
        assert!(
            db.get_music_file_detail(&song.meta.id).unwrap().is_some(),
            "protected {}",
            song.meta.title
        );
    }
    for song in &songs[9..] {
        assert!(db.get_music_file_detail(&song.meta.id).unwrap().is_none());
    }
    assert_eq!(db.get_list_entry_ids(&queue.id).unwrap(), entries);
    assert_eq!(db.get_list_music_ids(&queue.id).unwrap(), vec![id(2), id(1), id(1)]);
    assert!(db.get_list_music_ids(&mirror.id).unwrap().is_empty());
    db.list_music_replace_all(&queue.id, &[]).unwrap();
    db.list_music_replace_all(&playlist.id, &[]).unwrap();
    db.set_music_liked(&id(3), false).unwrap();
    {
        let conn = db.sqlite.conn.lock().unwrap();
        conn.execute("DELETE FROM music_metadata_maintenance WHERE music_id=?1", [id(5)])
            .unwrap();
        conn.execute("DELETE FROM music_resource_instance WHERE music_id=?1", [id(6)])
            .unwrap();
        conn.execute("UPDATE library SET source=NULL WHERE id='subscription'", [])
            .unwrap();
        conn.execute("DELETE FROM external_source_root WHERE library_id='external'", [])
            .unwrap();
    }
    let released = db
        .cleanup_catalog(&CleanupCatalogInvoke {
            library_id: None,
            limit: 50,
        })
        .unwrap();
    assert_eq!(released.deleted, 8);
    assert!(!released.has_more);
    assert_eq!(db.table_count("music").unwrap(), 0);
    db.batch_insert_music(vec![songs[9].clone()]).unwrap();
    assert_eq!(db.get_music_file_detail(&id(9)).unwrap().unwrap().meta.title, "unkept");
}

#[test]
fn catalog_cleanup_local_scope_is_bounded_to_its_subtree() {
    let directory = tempfile::tempdir().unwrap();
    let db = AppDb::new_for_test(directory.path()).unwrap();
    let first = music("inside");
    let second = music("outside");
    db.batch_insert_music(vec![first.clone(), second.clone()]).unwrap();
    db.create_library(&Library::empty("parent".into())).unwrap();
    let mut child = Library::empty("child".into());
    child.parent_id = Some("parent".into());
    db.create_library(&child).unwrap();
    db.create_library(&Library::empty("other".into())).unwrap();
    {
        let conn = db.sqlite.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO catalog_library_member(library_id,music_id) VALUES('child',?1),('other',?2)",
            params![first.meta.id, second.meta.id],
        )
        .unwrap();
    }
    let result = db
        .cleanup_catalog(&CleanupCatalogInvoke {
            library_id: Some("parent".into()),
            limit: 20,
        })
        .unwrap();
    assert_eq!(result.deleted, 1);
    assert!(db.get_music_file_detail(&first.meta.id).unwrap().is_none());
    assert!(db.get_music_file_detail(&second.meta.id).unwrap().is_some());
    assert!(
        db.cleanup_catalog(&CleanupCatalogInvoke {
            library_id: None,
            limit: 0
        })
        .is_err()
    );
}

#[test]
fn catalog_cleanup_all_finishes_multiple_batches_and_preserves_retained_music() {
    let directory = tempfile::tempdir().unwrap();
    let db = AppDb::new_for_test(directory.path()).unwrap();
    let songs: Vec<_> = (0..8).map(|index| music(&format!("cleanup-{index}"))).collect();
    db.batch_insert_music(songs.clone()).unwrap();
    db.set_music_liked(&songs[0].meta.id, true).unwrap();
    let result = db
        .cleanup_catalog_all(&CleanupCatalogInvoke {
            library_id: None,
            limit: 2,
        })
        .unwrap();
    assert_eq!(result.deleted, 7);
    assert!(!result.has_more);
    assert_eq!(result.skipped, 1);
    assert_eq!(db.table_count("music").unwrap(), 1);
    assert!(db.get_music_file_detail(&songs[0].meta.id).unwrap().is_some());
}
