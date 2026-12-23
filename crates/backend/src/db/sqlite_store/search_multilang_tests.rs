//! 多语言模糊搜索集成测试（spec §10 边界情况矩阵）
//!
//! 使用 `bun run ly verify run -p lianyin-backend --lib -E 'test(db::sqlite_store::search_multilang_tests::)'` 运行。
#![cfg(test)]

use std::collections::HashSet;

use tempfile::TempDir;

use iroh::SecretKey;
use lianyin_share::structs::{
    invoke::{CompleteSourceDescriptor, LibraryPlayScope, SourceSortDescriptor},
    library::{Library, LibraryMeta, LibraryPrivate, LibraryStats},
    music::{
        ArtistCredit, ArtistCreditMember, CatalogIdentifier, CatalogIdentifierKind, Music, MusicId, MusicMeta,
        MusicPrivate, ReleaseEvidence, ScrapeStatus,
    },
    music_list::{ListKind, MusicList, SortField, SortOrder, SourceType},
    query::{AlbumSortField, ArtistSortField},
    sharing::{ContentSource, MusicOrigin, RemoteSource},
};
use rusqlite::{Connection, OptionalExtension, params};
use rusqlite_migration::{M, Migrations};

use super::SqliteStore;

fn tmp_store() -> (TempDir, std::path::PathBuf, SqliteStore) {
    let temp_dir = tempfile::tempdir().unwrap();
    let db_path = temp_dir.path().join("lianyin.db");
    let auth_public_key = SecretKey::generate().public();
    let store = SqliteStore::new(&db_path, auth_public_key).unwrap();
    (temp_dir, db_path, store)
}

fn test_music_id(seed: &str) -> MusicId {
    let mut bytes = [0_u8; 16];
    for (index, byte) in seed.bytes().enumerate() {
        let primary = index % 16;
        let secondary = (index * 7 + 3) % 16;
        bytes[primary] = bytes[primary].wrapping_add(byte);
        bytes[secondary] ^= byte.rotate_left((index % 8) as u32);
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    uuid::Uuid::from_bytes(bytes).into()
}

fn test_music_id_str(seed: &str) -> String {
    test_music_id(seed).to_string()
}

fn mk(id: &str, title: &str, artist: &str, album: &str, album_artist: &str) -> Music {
    Music {
        meta: MusicMeta {
            id: test_music_id(id),
            hash: format!("hash-{id}"),
            title: title.into(),
            artist: artist.into(),
            album: album.into(),
            album_artist: album_artist.into(),
            origin_type: "Local".into(),
            ..Default::default()
        },
        detail: Default::default(),
        private: MusicPrivate {
            local_path: format!("/tmp/test/{id}.mp3"),
            ..Default::default()
        },
    }
}

fn seed(store: &SqliteStore) {
    let fixtures = vec![
        // 1-3 周杰伦
        mk("m1", "七里香", "周杰伦", "七里香", "周杰伦"),
        mk("m2", "稻香", "周杰伦", "魔杰座", "周杰伦"),
        mk("m3", "青花瓷", "周杰伦", "我很忙", "周杰伦"),
        // 4 多音字 重庆
        mk("m4", "重庆森林", "王菲", "重庆之歌", "王菲"),
        // 5 Beyoncé（带变音符）
        mk("m5", "Halo", "Beyoncé", "I Am... Sasha Fierce", "Beyoncé"),
        // 6 日文
        mk("m6", "First Love", "宇多田ヒカル", "First Love", "宇多田ヒカル"),
        // 7 韩文
        mk("m7", "Dynamite", "방탄소년단", "BE", "방탄소년단"),
        // 8-12 纯英文
        mk("m8", "Love Story", "Taylor Swift", "Fearless", "Taylor Swift"),
        mk("m9", "Yesterday", "The Beatles", "Help!", "The Beatles"),
        mk("m10", "Rolling in the Deep", "Adele", "21", "Adele"),
        mk("m11", "Shape of You", "Ed Sheeran", "Divide", "Ed Sheeran"),
        mk("m12", "Hey Jude", "The Beatles", "Hey Jude", "The Beatles"),
        // 13-14 多音字歧义
        mk("m13", "重阳节", "华语合集", "节日歌", "华语合集"),
        mk("m14", "银行职员之歌", "测试", "测试专辑", "测试"),
        // 15 emoji
        mk("m15", "🎵🎶", "DJ Neon", "Emoji Album", "DJ Neon"),
        // 16 长标题
        mk(
            "m16",
            "A Very Long Song Title That Exceeds Normal Length To Verify Truncation Behavior Works As Intended",
            "Long Title Band",
            "Long Album",
            "Long Title Band",
        ),
    ];
    store.batch_insert_music(fixtures).unwrap();
    store.rebuild_fts_index().unwrap();
}

fn create_local_library(store: &SqliteStore, id: &str, name: &str) {
    create_scoped_library(store, id, name, true, false, false, true, None, None);
}

fn create_scoped_library(
    store: &SqliteStore,
    id: &str,
    name: &str,
    enabled: bool,
    shared: bool,
    is_scanning: bool,
    scrape_ready: bool,
    parent_id: Option<&str>,
    source: Option<ContentSource>,
) {
    store
        .create_library(&Library {
            meta: LibraryMeta {
                id: id.to_string(),
                path: format!("/tmp/{id}"),
                name: name.to_string(),
                cover_hash: String::new(),
            },
            stats: LibraryStats::default(),
            private: LibraryPrivate {
                scan_policy: Default::default(),
                external: None,
                enabled,
                is_scanning,
                scrape_ready,
                last_scanned: None,
                shared,
                source,
                is_default: false,
            },
            parent_id: parent_id.map(str::to_string),
        })
        .unwrap();
}

fn scoped_music(
    id: &str,
    title: &str,
    artist: &str,
    album: &str,
    library_id: Option<&str>,
    origin: MusicOrigin,
    canonical_id: Option<MusicId>,
    duration_ms: u32,
    year: u16,
    cover_hash: &str,
    album_cover_hash: &str,
) -> Music {
    let origin_type = match &origin {
        MusicOrigin::Local => "Local",
        MusicOrigin::Remote { .. } => "Remote",
    };
    // This visibility fixture describes one identified artist/release across roots.
    let credit = ArtistCredit {
        display: artist.into(),
        members: vec![ArtistCreditMember {
            name: artist.into(),
            identifiers: vec![CatalogIdentifier {
                kind: CatalogIdentifierKind::Artist,
                authority: "musicbrainz".into(),
                value: test_music_id(artist).to_string(),
            }],
            ..Default::default()
        }],
        ..Default::default()
    };
    Music {
        meta: MusicMeta {
            id: test_music_id(id),
            hash: format!("hash-{id}"),
            title: title.into(),
            artist: artist.into(),
            artists: vec![artist.into()],
            album: album.into(),
            album_artist: artist.into(),
            artist_credit: credit.clone(),
            release: ReleaseEvidence {
                credit,
                identifiers: vec![CatalogIdentifier {
                    kind: CatalogIdentifierKind::Release,
                    authority: "musicbrainz".into(),
                    value: test_music_id(&format!("{artist}:{album}")).to_string(),
                }],
                ..Default::default()
            },
            cover_hash: cover_hash.into(),
            album_cover_hash: album_cover_hash.into(),
            duration_ms,
            year,
            origin_type: origin_type.into(),
            ..Default::default()
        },
        detail: Default::default(),
        private: MusicPrivate {
            local_path: format!("/tmp/test/{id}.mp3"),
            library_id: library_id.map(str::to_string),
            origin,
            scrape_status: ScrapeStatus::Completed,
            canonical_id: canonical_id.map(|id| id.to_string()),
            ..Default::default()
        },
    }
}

fn remote_origin(seed: &str) -> MusicOrigin {
    MusicOrigin::Remote {
        endpoints: vec![RemoteSource {
            endpoint_id: "endpoint-a".to_string(),
            remote_id: test_music_id(seed),
        }],
    }
}

fn seed_scoped_search_matrix(store: &SqliteStore) {
    create_scoped_library(
        store,
        "direct-shared",
        "Direct Shared",
        true,
        true,
        false,
        true,
        None,
        None,
    );
    create_scoped_library(store, "shared-root", "Shared Root", true, true, false, true, None, None);
    create_scoped_library(
        store,
        "ready-child",
        "Ready Child",
        true,
        false,
        false,
        true,
        Some("shared-root"),
        None,
    );
    create_scoped_library(
        store,
        "private-root",
        "Private Root",
        true,
        false,
        false,
        true,
        None,
        None,
    );
    create_scoped_library(
        store,
        "scanning-child",
        "Scanning Child",
        true,
        false,
        true,
        true,
        Some("shared-root"),
        None,
    );
    create_scoped_library(
        store,
        "unready-child",
        "Unready Child",
        true,
        false,
        false,
        false,
        Some("shared-root"),
        None,
    );
    create_scoped_library(
        store,
        "unready-ancestor",
        "Unready Ancestor",
        true,
        true,
        false,
        false,
        None,
        None,
    );
    create_scoped_library(
        store,
        "ready-child-under-unready-ancestor",
        "Ready Child Under Unready Ancestor",
        true,
        false,
        false,
        true,
        Some("unready-ancestor"),
        None,
    );
    create_scoped_library(
        store,
        "remote-source-child",
        "Remote Source Child",
        true,
        false,
        false,
        true,
        Some("shared-root"),
        Some(ContentSource::default()),
    );
    create_scoped_library(
        store,
        "remote-source-ancestor",
        "Remote Source Ancestor",
        true,
        true,
        false,
        true,
        None,
        Some(ContentSource::default()),
    );
    create_scoped_library(
        store,
        "ready-child-under-remote-source-ancestor",
        "Ready Child Under Remote Source Ancestor",
        true,
        false,
        false,
        true,
        Some("remote-source-ancestor"),
        None,
    );
    create_scoped_library(
        store,
        "scanning-ancestor",
        "Scanning Ancestor",
        true,
        true,
        true,
        true,
        None,
        None,
    );
    create_scoped_library(
        store,
        "child-under-scanning",
        "Child Under Scanning",
        true,
        false,
        false,
        true,
        Some("scanning-ancestor"),
        None,
    );

    let visible_direct_id = test_music_id("scope-visible-direct");
    let visible_child_id = test_music_id("scope-visible-child");
    let private_canonical_id = test_music_id("scope-private-canonical");
    store
        .batch_insert_music(vec![
            scoped_music(
                "scope-visible-direct",
                "ScopeProbe Visible Direct",
                "ScopeArtist",
                "Scope Album",
                Some("direct-shared"),
                MusicOrigin::Local,
                None,
                100,
                2024,
                "VISIBLE-DIRECT-COVER",
                "VISIBLE-ALBUM-COVER-A",
            ),
            scoped_music(
                "scope-visible-child",
                "ScopeProbe Visible Child",
                "ScopeArtist",
                "Scope Album",
                Some("ready-child"),
                MusicOrigin::Local,
                None,
                200,
                2025,
                "VISIBLE-CHILD-COVER",
                "VISIBLE-ALBUM-COVER-B",
            ),
            scoped_music(
                "scope-private",
                "ScopeProbe Private",
                "ScopeArtist",
                "Scope Album",
                Some("private-root"),
                MusicOrigin::Local,
                None,
                400,
                2030,
                "ZZZ-HIDDEN-PRIVATE-COVER",
                "ZZZ-HIDDEN-PRIVATE-ALBUM-COVER",
            ),
            scoped_music(
                "scope-orphan",
                "ScopeProbe Orphan",
                "ScopeArtist",
                "Scope Album",
                None,
                MusicOrigin::Local,
                None,
                800,
                2031,
                "ZZZ-HIDDEN-ORPHAN-COVER",
                "ZZZ-HIDDEN-ORPHAN-ALBUM-COVER",
            ),
            scoped_music(
                "scope-remote-origin",
                "ScopeProbe Remote Origin",
                "ScopeArtist",
                "Scope Album",
                Some("direct-shared"),
                remote_origin("remote-origin"),
                None,
                1600,
                2032,
                "VISIBLE-REMOTE-ORIGIN-COVER",
                "VISIBLE-REMOTE-ORIGIN-ALBUM-COVER",
            ),
            scoped_music(
                "scope-scanning-child",
                "ScopeProbe Scanning Child",
                "ScopeArtist",
                "Scope Album",
                Some("scanning-child"),
                MusicOrigin::Local,
                None,
                3200,
                2033,
                "VISIBLE-SCANNING-COVER",
                "VISIBLE-SCANNING-ALBUM-COVER",
            ),
            scoped_music(
                "scope-unready-child",
                "ScopeProbe Unready Child",
                "ScopeArtist",
                "Scope Album",
                Some("unready-child"),
                MusicOrigin::Local,
                None,
                6400,
                2034,
                "VISIBLE-UNREADY-COVER",
                "VISIBLE-UNREADY-ALBUM-COVER",
            ),
            scoped_music(
                "scope-remote-source-library",
                "ScopeProbe Remote Source Library",
                "ScopeArtist",
                "Scope Album",
                Some("remote-source-child"),
                MusicOrigin::Local,
                None,
                12800,
                2035,
                "VISIBLE-REMOTE-SOURCE-COVER",
                "VISIBLE-REMOTE-SOURCE-ALBUM-COVER",
            ),
            scoped_music(
                "scope-ready-child-under-unready-ancestor",
                "ScopeProbe Ready Child Under Unready Ancestor",
                "ScopeArtist",
                "Scope Album",
                Some("ready-child-under-unready-ancestor"),
                MusicOrigin::Local,
                None,
                12900,
                2035,
                "VISIBLE-UNREADY-ANCESTOR-COVER",
                "VISIBLE-UNREADY-ANCESTOR-ALBUM-COVER",
            ),
            scoped_music(
                "scope-ready-child-under-remote-source-ancestor",
                "ScopeProbe Ready Child Under Remote Source Ancestor",
                "ScopeArtist",
                "Scope Album",
                Some("ready-child-under-remote-source-ancestor"),
                MusicOrigin::Local,
                None,
                13000,
                2035,
                "VISIBLE-REMOTE-SOURCE-ANCESTOR-COVER",
                "VISIBLE-REMOTE-SOURCE-ANCESTOR-ALBUM-COVER",
            ),
            scoped_music(
                "scope-child-under-scanning",
                "ScopeProbe Child Under Scanning",
                "ScopeArtist",
                "Scope Album",
                Some("child-under-scanning"),
                MusicOrigin::Local,
                None,
                25600,
                2036,
                "VISIBLE-ANCESTOR-COVER",
                "VISIBLE-ANCESTOR-ALBUM-COVER",
            ),
            scoped_music(
                "scope-private-canonical",
                "ScopeProbe Private Canonical",
                "ScopeArtist",
                "Scope Album",
                Some("private-root"),
                MusicOrigin::Local,
                None,
                51200,
                2037,
                "ZZZ-HIDDEN-CANONICAL-COVER",
                "ZZZ-HIDDEN-CANONICAL-ALBUM-COVER",
            ),
            scoped_music(
                "scope-canonical-escape",
                "ScopeProbe Canonical Escape",
                "ScopeArtist",
                "Scope Album",
                Some("direct-shared"),
                MusicOrigin::Local,
                Some(private_canonical_id),
                102400,
                2038,
                "ZZZ-HIDDEN-CANONICAL-ESCAPE-COVER",
                "ZZZ-HIDDEN-CANONICAL-ESCAPE-ALBUM-COVER",
            ),
            scoped_music(
                "scope-private-requested-visible-canonical",
                "ScopeProbe Private Requested Visible Canonical",
                "ScopeArtist",
                "Scope Album",
                Some("private-root"),
                MusicOrigin::Local,
                Some(visible_direct_id.clone()),
                204800,
                2039,
                "ZZZ-HIDDEN-PRIVATE-REQUESTED-COVER",
                "ZZZ-HIDDEN-PRIVATE-REQUESTED-ALBUM-COVER",
            ),
            scoped_music(
                "scope-pagination-visible",
                "ScopeProbe Pagination Visible",
                "ScopePageArtist",
                "Scope Page Album",
                Some("ready-child"),
                MusicOrigin::Local,
                None,
                50,
                2026,
                "VISIBLE-PAGE-COVER",
                "VISIBLE-PAGE-ALBUM-COVER",
            ),
        ])
        .unwrap();

    assert_ne!(visible_child_id, visible_direct_id);
    // Legacy aliases enter through migration, never through ordinary metadata writes.
    store.install_legacy_music_routes_for_test().unwrap();
    store.rebuild_fts_index().unwrap();
}

fn explicit_list(id: &str, name: &str) -> MusicList {
    MusicList {
        id: id.to_string(),
        kind: ListKind::Collection,
        name: name.to_string(),
        source_type: SourceType::Explicit,
        ..Default::default()
    }
}

fn search(store: &SqliteStore, q: &str) -> Vec<String> {
    store
        .search_musics(q, 0, 100)
        .unwrap()
        .items
        .into_iter()
        .map(|m| m.id.to_string())
        .collect()
}

fn sorted_music_ids(items: impl IntoIterator<Item = MusicMeta>) -> Vec<String> {
    let mut ids: Vec<String> = items.into_iter().map(|music| music.id.to_string()).collect();
    ids.sort();
    ids
}

fn expected_visible_scoped_music_ids() -> Vec<String> {
    let mut ids = vec![
        test_music_id_str("scope-pagination-visible"),
        // Shared adopted descriptions remain public regardless of their remote source.
        test_music_id_str("scope-remote-source-library"),
        test_music_id_str("scope-ready-child-under-remote-source-ancestor"),
        test_music_id_str("scope-visible-child"),
        test_music_id_str("scope-visible-direct"),
        // Readiness and old origin labels do not hide registered local resources.
        test_music_id_str("scope-remote-origin"),
        test_music_id_str("scope-scanning-child"),
        test_music_id_str("scope-unready-child"),
        test_music_id_str("scope-ready-child-under-unready-ancestor"),
        test_music_id_str("scope-child-under-scanning"),
    ];
    ids.sort();
    ids
}

fn scoped_hidden_music_ids() -> Vec<String> {
    vec![
        test_music_id_str("scope-private"),
        test_music_id_str("scope-orphan"),
        test_music_id_str("scope-private-canonical"),
        test_music_id_str("scope-canonical-escape"),
        test_music_id_str("scope-private-requested-visible-canonical"),
    ]
}

#[test]
fn search_musics_scoped_to_public_shared_local_rows() {
    let (dir, _db, store) = tmp_store();
    seed_scoped_search_matrix(&store);

    let result = store.search_public_shared_musics("ScopeProbe", 0, 50).unwrap();
    let returned_ids = sorted_music_ids(result.items);

    assert_eq!(returned_ids, expected_visible_scoped_music_ids());
    assert_eq!(result.total, 10);
    assert!(!result.has_more);
    let hidden_ids = scoped_hidden_music_ids();
    assert!(returned_ids.iter().all(|id| !hidden_ids.contains(id)));
    drop(store);
    dir.close().unwrap();
}

#[test]
fn search_musics_exact_scoped_to_public_shared_local_rows() {
    let (dir, _db, store) = tmp_store();
    seed_scoped_search_matrix(&store);

    let result = store
        .search_public_shared_musics_exact("ScopeProbe", 0, 50, &SortField::Title, &SortOrder::Asc)
        .unwrap();
    let returned_ids = sorted_music_ids(result.items);

    assert_eq!(returned_ids, expected_visible_scoped_music_ids());
    assert_eq!(result.total, 10);
    assert!(!result.has_more);
    let hidden_ids = scoped_hidden_music_ids();
    assert!(returned_ids.iter().all(|id| !hidden_ids.contains(id)));
    drop(store);
    dir.close().unwrap();
}

#[test]
fn search_albums_aggregates_only_public_shared_local_rows() {
    let (dir, _db, store) = tmp_store();
    seed_scoped_search_matrix(&store);

    let result = store
        .search_public_shared_albums("Scope Album", 0, 10, &AlbumSortField::Name, &SortOrder::Asc)
        .unwrap();

    assert_eq!(result.total, 1);
    assert!(!result.has_more);
    assert_eq!(result.items.len(), 1);
    let album = &result.items[0];
    assert_eq!(album.album, "Scope Album");
    assert_eq!(album.album_artist, "ScopeArtist");
    assert_eq!(album.track_count, 9);
    assert_eq!(album.total_duration_ms, 75_800);
    let mut visible_members = store
        .get_list_music(
            expected_visible_scoped_music_ids()
                .into_iter()
                .map(|id| MusicId::try_from(id).unwrap())
                .collect(),
        )
        .unwrap();
    visible_members.retain(|music| music.meta.album == "Scope Album");
    visible_members.sort_by(|a, b| a.meta.id.cmp(&b.meta.id));
    assert_eq!(album.year, visible_members[0].meta.year);
    assert!(album.cover_hash.starts_with("VISIBLE-"));
    assert!(album.album_cover_hash.starts_with("VISIBLE-"));
    assert!(!album.cover_hash.starts_with("ZZZ-HIDDEN"));
    assert!(!album.album_cover_hash.starts_with("ZZZ-HIDDEN"));
    drop(store);
    dir.close().unwrap();
}

#[test]
fn search_artists_aggregates_only_public_shared_local_rows() {
    let (dir, _db, store) = tmp_store();
    seed_scoped_search_matrix(&store);

    let result = store
        .search_public_shared_artists("ScopeArtist", 0, 10, &ArtistSortField::Name, &SortOrder::Asc)
        .unwrap();

    assert_eq!(result.total, 1);
    assert!(!result.has_more);
    assert_eq!(result.items.len(), 1);
    let artist = &result.items[0];
    assert_eq!(artist.artist, "ScopeArtist");
    assert_eq!(artist.album_count, 1);
    assert_eq!(artist.track_count, 9);
    assert_eq!(artist.total_duration_ms, 75_800);
    assert!(artist.avatar_cover_hash.starts_with("VISIBLE-"));
    assert!(!artist.avatar_cover_hash.starts_with("ZZZ-HIDDEN"));
    drop(store);
    dir.close().unwrap();
}

#[test]
fn search_scoped_total_and_has_more_use_filtered_rows() {
    let (dir, _db, store) = tmp_store();
    seed_scoped_search_matrix(&store);

    let result = store
        .search_public_shared_musics_exact("ScopeProbe", 1, 1, &SortField::Title, &SortOrder::Asc)
        .unwrap();

    assert_eq!(result.total, 10);
    assert_eq!(result.items.len(), 1);
    assert!(result.has_more);
    let returned_id = result.items[0].id.to_string();
    assert!(expected_visible_scoped_music_ids().contains(&returned_id));
    drop(store);
    dir.close().unwrap();
}

#[test]
fn fresh_schema_has_search_key_columns() {
    let (dir, _db, store) = tmp_store();
    let conn = store.conn.lock().unwrap();
    for column in [
        "title_exact_key",
        "artist_exact_key",
        "album_exact_key",
        "album_artist_exact_key",
        "title_sort_key",
        "artist_sort_key",
        "album_sort_key",
        "album_artist_sort_key",
    ] {
        let exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('music') WHERE name = ?1",
                [column],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(exists, 1, "missing column {column}");
    }
    drop(conn);
    drop(store);
    dir.close().unwrap();
}

#[test]
fn fresh_schema_has_script_sort_columns() {
    let (dir, _db, store) = tmp_store();
    let conn = store.conn.lock().unwrap();
    for column in [
        "title_script_bucket",
        "title_script_local_key",
        "artist_script_bucket",
        "artist_script_local_key",
        "album_script_bucket",
        "album_script_local_key",
        "album_artist_script_bucket",
        "album_artist_script_local_key",
    ] {
        let exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('music') WHERE name = ?1",
                [column],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(exists, 1, "missing column {column}");
    }
    drop(conn);
    drop(store);
    dir.close().unwrap();
}

#[test]
fn fresh_schema_has_music_list_metadata_visibility_and_baseline_revision() {
    let (dir, _db, store) = tmp_store();
    let conn = store.conn.lock().unwrap();
    for column in ["description", "note"] {
        assert_music_list_text_not_null_empty_default(&conn, column);
    }
    for column in ["is_visible", "baseline_revision"] {
        let exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('music_list') WHERE name = ?1",
                [column],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(exists, 1, "missing column {column}");
    }
    drop(conn);
    drop(store);
    dir.close().unwrap();
}

fn assert_music_list_text_not_null_empty_default(conn: &Connection, column: &str) {
    let (column_type, notnull, default_value): (String, i64, Option<String>) = conn
        .query_row(
            "SELECT type, \"notnull\", dflt_value FROM pragma_table_info('music_list') WHERE name = ?1",
            [column],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();

    assert_eq!(column_type, "TEXT", "unexpected music_list.{column} type");
    assert_eq!(notnull, 1, "music_list.{column} should be NOT NULL");
    assert_eq!(
        default_value.as_deref(),
        Some("''"),
        "music_list.{column} should default to empty string"
    );
}

#[test]
fn fresh_schema_uses_entry_id_primary_key_for_list_music() {
    let (dir, _db, store) = tmp_store();
    let conn = store.conn.lock().unwrap();
    let pk_columns: Vec<(String, i64)> = conn
        .prepare("PRAGMA table_info('list_music')")
        .unwrap()
        .query_map([], |row| Ok((row.get::<_, String>(1)?, row.get::<_, i64>(5)?)))
        .unwrap()
        .filter_map(Result::ok)
        .filter(|(_, pk)| *pk > 0)
        .collect();

    assert_eq!(pk_columns, vec![("entry_id".to_string(), 1)]);

    let entry_index_exists: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM pragma_index_list('list_music') WHERE name = 'idx_lm_list_entry'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(entry_index_exists, 1, "missing idx_lm_list_entry");
    drop(conn);
    drop(store);
    dir.close().unwrap();
}

#[test]
fn fresh_schema_has_search_key_indexes() {
    let (dir, _db, store) = tmp_store();
    let conn = store.conn.lock().unwrap();
    for index in [
        "idx_music_title_exact",
        "idx_music_artist_exact",
        "idx_music_album_exact",
        "idx_music_album_artist_exact",
        "idx_music_lib_title_key",
        "idx_music_lib_artist_key",
        "idx_music_lib_album_key",
        "idx_music_lib_artist_group_key",
        "idx_music_lib_album_group_key",
    ] {
        let exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_index_list('music') WHERE name = ?1",
                [index],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(exists, 1, "missing index {index}");
    }
    drop(conn);
    drop(store);
    dir.close().unwrap();
}

#[test]
fn fresh_schema_complete_tables_and_columns_match_final_baseline() {
    let (dir, _db, store) = tmp_store();
    let conn = store.conn.lock().unwrap();

    for table in [
        "music",
        "music_list",
        "list_music",
        "musiclist_revision",
        "resource_fact_locator",
    ] {
        let exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                [table],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(exists, 1, "missing table {table}");
    }

    let revision_fk: Option<String> = conn
        .query_row(
            "SELECT on_delete FROM pragma_foreign_key_list('musiclist_revision') \
             WHERE \"from\" = 'musiclist_id' AND \"table\" = 'music_list' AND \"to\" = 'id'",
            [],
            |row| row.get(0),
        )
        .optional()
        .unwrap();
    assert_eq!(
        revision_fk.as_deref(),
        Some("CASCADE"),
        "musiclist_revision.musiclist_id should cascade-delete with music_list.id"
    );

    for (table, columns) in [
        (
            "music_list",
            vec!["description", "note", "is_visible", "baseline_revision"],
        ),
        ("list_music", vec!["entry_id", "list_id", "music_id", "sort_order"]),
    ] {
        for column in columns {
            let exists: i64 = conn
                .query_row(
                    &format!("SELECT COUNT(*) FROM pragma_table_info('{table}') WHERE name = ?1"),
                    [column],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(exists, 1, "missing {table}.{column}");
        }
    }
    for column in ["description", "note"] {
        assert_music_list_text_not_null_empty_default(&conn, column);
    }

    let legacy_id_exists: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('list_music') WHERE name = 'id'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(legacy_id_exists, 0, "legacy list_music.id should be removed");

    drop(conn);
    drop(store);
    dir.close().unwrap();
}

#[test]
fn fresh_schema_complete_indexes_match_final_baseline() {
    let (dir, _db, store) = tmp_store();
    let conn = store.conn.lock().unwrap();

    for index in [
        "idx_music_artist_avatar",
        "idx_music_title_key",
        "idx_music_artist_key",
        "idx_music_album_key",
        "idx_music_lib_title_key",
        "idx_music_lib_artist_key",
        "idx_music_lib_album_key",
        "idx_music_lib_album_group_key",
        "idx_music_lib_artist_group_key",
        "idx_lm_list_entry",
        "idx_music_list_favorited_visible",
        "idx_qwo_entry_id",
        "idx_qsb_entry_id",
        "idx_resource_fact_locator_source",
    ] {
        let exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = ?1",
                [index],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(exists, 1, "missing index {index}");
    }

    drop(conn);
    drop(store);
    dir.close().unwrap();
}

fn historical_v1_with_music(music: &Music) -> (TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("lianyin.db");
    let mut conn = Connection::open(&db_path).unwrap();
    Migrations::new(vec![M::up(include_str!("../../../migrations/001_init_v2.sql"))])
        .to_latest(&mut conn)
        .unwrap();
    conn.execute(
        "INSERT INTO music(id, hash, title) VALUES (?1, ?2, ?3)",
        params![music.meta.id, music.meta.hash, music.meta.title],
    )
    .unwrap();
    (dir, db_path)
}

#[test]
fn migration_v2_restores_artist_avatar_index_and_preserves_music() {
    let music = mk("migration-v2", "保留的歌曲", "保留的艺人", "保留的专辑", "保留的艺人");
    let music_id = music.meta.id.to_string();
    let (dir, db_path) = historical_v1_with_music(&music);

    let reopened = SqliteStore::new(&db_path, SecretKey::generate().public()).unwrap();
    let conn = reopened.conn.lock().unwrap();
    let index_exists: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_music_artist_avatar'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(index_exists, 1, "migration did not restore idx_music_artist_avatar");
    let stored_title: String = conn
        .query_row("SELECT title FROM music WHERE id = ?1", [music_id], |row| row.get(0))
        .unwrap();
    assert_eq!(stored_title, "保留的歌曲");
    assert_eq!(super::migrations().pending_migrations(&conn).unwrap(), 0);

    drop(conn);
    drop(reopened);

    let reopened_again = SqliteStore::new(&db_path, SecretKey::generate().public()).unwrap();
    let conn = reopened_again.conn.lock().unwrap();
    let index_exists: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_music_artist_avatar'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(index_exists, 1, "repeated reopen lost idx_music_artist_avatar");
    assert_eq!(super::migrations().pending_migrations(&conn).unwrap(), 0);

    drop(conn);
    drop(reopened_again);
    dir.close().unwrap();
}

#[test]
fn migration_v2_failure_rolls_back_and_preserves_music() {
    let music = mk(
        "migration-v2-rollback",
        "回滚保留歌曲",
        "回滚艺人",
        "回滚专辑",
        "回滚艺人",
    );
    let music_id = music.meta.id.to_string();
    let (dir, db_path) = historical_v1_with_music(&music);

    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(include_str!(
            "../../../migrations/002_remote_music_localization_indexes.sql"
        ))
        .unwrap();
    }

    let error = match SqliteStore::new(&db_path, SecretKey::generate().public()) {
        Ok(_) => panic!("migration should fail when the version 2 index already exists"),
        Err(error) => error,
    };
    assert!(
        format!("{error:?}").contains("idx_music_artist_avatar"),
        "unexpected migration error: {error:?}"
    );

    let conn = Connection::open(&db_path).unwrap();
    let stored_title: String = conn
        .query_row("SELECT title FROM music WHERE id = ?1", [music_id], |row| row.get(0))
        .unwrap();
    assert_eq!(stored_title, "回滚保留歌曲");
    let user_version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0)).unwrap();
    assert_eq!(user_version, 1, "failed migration advanced user_version");

    drop(conn);
    dir.close().unwrap();
}

fn assert_current_baseline_database_missing_delete_index_fails_and_preserves_database(index: &str) {
    let (dir, db_path, store) = tmp_store();

    {
        let conn = store.conn.lock().unwrap();
        conn.execute_batch(&format!("DROP INDEX {index};")).unwrap();
    }
    drop(store);

    let err = match SqliteStore::new(&db_path, SecretKey::generate().public()) {
        Ok(_) => panic!("baseline database missing delete indexes should fail to open"),
        Err(err) => err,
    };
    let message = err.to_string();
    let debug_message = format!("{err:?}");
    assert!(
        debug_message.contains(&format!("missing index {index}")),
        "unexpected error chain: {debug_message}"
    );
    assert!(message.contains("Keep the database"), "unexpected error: {message}");
    assert!(!message.contains("Delete"), "unexpected error: {message}");
    assert!(!message.contains("rebuild"), "unexpected error: {message}");
    assert!(db_path.exists());

    dir.close().unwrap();
}

#[test]
fn current_baseline_database_missing_qwo_delete_index_fails_and_preserves_database() {
    assert_current_baseline_database_missing_delete_index_fails_and_preserves_database("idx_qwo_entry_id");
}

#[test]
fn current_baseline_database_missing_qsb_delete_index_fails_and_preserves_database() {
    assert_current_baseline_database_missing_delete_index_fails_and_preserves_database("idx_qsb_entry_id");
}

#[test]
fn old_version_database_fails_and_preserves_database() {
    let temp_dir = tempfile::tempdir().unwrap();
    let db_path = temp_dir.path().join("lianyin.db");

    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch("PRAGMA user_version = 7;").unwrap();
    }

    let err = match SqliteStore::new(&db_path, SecretKey::generate().public()) {
        Ok(_) => panic!("legacy database should fail to open after migration squash"),
        Err(err) => err,
    };
    let message = err.to_string();
    assert!(message.contains("Keep the database"), "unexpected error: {message}");
    assert!(!message.contains("Delete"), "unexpected error: {message}");
    assert!(!message.contains("rebuild"), "unexpected error: {message}");
    assert!(db_path.exists());

    temp_dir.close().unwrap();
}

#[test]
fn legacy_version_1_baseline_database_fails_and_preserves_database() {
    let temp_dir = tempfile::tempdir().unwrap();
    let db_path = temp_dir.path().join("lianyin.db");

    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "PRAGMA user_version = 1;
             CREATE TABLE library (
                 id TEXT PRIMARY KEY
             );
             CREATE TABLE music (
                 id TEXT PRIMARY KEY,
                 title TEXT NOT NULL DEFAULT '',
                 title_norm TEXT NOT NULL DEFAULT '',
                 title_exact_key TEXT NOT NULL DEFAULT '',
                 title_sort_key TEXT NOT NULL DEFAULT '',
                 artist TEXT NOT NULL DEFAULT '',
                 artist_norm TEXT NOT NULL DEFAULT '',
                 artist_exact_key TEXT NOT NULL DEFAULT '',
                 artist_sort_key TEXT NOT NULL DEFAULT '',
                 album TEXT NOT NULL DEFAULT '',
                 album_norm TEXT NOT NULL DEFAULT '',
                 album_exact_key TEXT NOT NULL DEFAULT '',
                 album_sort_key TEXT NOT NULL DEFAULT '',
                 album_artist TEXT NOT NULL DEFAULT '',
                 album_artist_norm TEXT NOT NULL DEFAULT '',
                 album_artist_exact_key TEXT NOT NULL DEFAULT '',
                 album_artist_sort_key TEXT NOT NULL DEFAULT '',
                 library_id TEXT REFERENCES library(id) ON DELETE SET NULL
             );
             CREATE TABLE music_list (
                 id TEXT PRIMARY KEY,
                 kind TEXT NOT NULL,
                 name TEXT NOT NULL DEFAULT '',
                 cover TEXT NOT NULL DEFAULT '',
                 creator TEXT NOT NULL DEFAULT '',
                 source_type TEXT NOT NULL DEFAULT 'explicit',
                 source_filter TEXT,
                 sort_by TEXT NOT NULL DEFAULT 'sort_order',
                 sort_order_dir TEXT NOT NULL DEFAULT 'asc',
                 shared BOOLEAN NOT NULL DEFAULT 0,
                 source_mode TEXT,
                 source_data TEXT,
                 music_count INTEGER NOT NULL DEFAULT 0
             );
             CREATE TABLE list_music (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 list_id TEXT NOT NULL REFERENCES music_list(id) ON DELETE CASCADE,
                 music_id TEXT NOT NULL,
                 sort_order INTEGER NOT NULL DEFAULT 0
             );",
        )
        .unwrap();
    }

    let err = match SqliteStore::new(&db_path, SecretKey::generate().public()) {
        Ok(_) => panic!("legacy version 1 database should fail to open after migration squash"),
        Err(err) => err,
    };
    let message = err.to_string();
    assert!(message.contains("version 1"), "unexpected error: {message}");
    assert!(message.contains("Keep the database"), "unexpected error: {message}");
    assert!(!message.contains("Delete"), "unexpected error: {message}");
    assert!(!message.contains("rebuild"), "unexpected error: {message}");
    assert!(db_path.exists());

    temp_dir.close().unwrap();
}

#[test]
fn update_music_metadata_refreshes_search_keys() {
    let (dir, _db, store) = tmp_store();
    let mut music = mk("upd1", "旧标题", "旧艺人", "旧专辑", "旧艺人");
    let music_id = test_music_id_str("upd1");
    store.batch_insert_music(vec![music.clone()]).unwrap();

    music.meta.title = "七里香".into();
    music.meta.artist = "周杰伦".into();
    music.meta.album = "魔杰座".into();
    music.meta.album_artist = "周杰伦".into();
    music.private.scrape_status = ScrapeStatus::Completed;
    store.update_music_metadata(&music).unwrap();

    let conn = store.conn.lock().unwrap();
    let (title_exact, title_sort, artist_exact, artist_sort): (String, String, String, String) = conn
        .query_row(
            "SELECT title_exact_key, title_sort_key, artist_exact_key, artist_sort_key FROM music WHERE id = ?1",
            [music_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(title_exact, crate::search::build_exact_match_key("七里香"));
    assert!(title_sort.starts_with("qili"), "unexpected title_sort: {title_sort}");
    assert_eq!(artist_exact, crate::search::build_exact_match_key("周杰伦"));
    assert!(
        artist_sort.starts_with("zhoujielun"),
        "unexpected artist_sort: {artist_sort}"
    );
    drop(conn);
    drop(store);
    dir.close().unwrap();
}

#[test]
fn existing_rows_are_backfilled_with_script_sort_fields_after_open() {
    let (dir, db_path, store) = tmp_store();
    let music = mk("backfill", "アイ", "Äi", "周专辑", "Äi");
    store.batch_insert_music(vec![music]).unwrap();
    {
        let conn = store.conn.lock().unwrap();
        conn.execute(
            "UPDATE music SET \
                title_script_bucket = 0, title_script_local_key = '', \
                artist_script_bucket = 0, artist_script_local_key = '', \
                album_script_bucket = 0, album_script_local_key = '', \
                album_artist_script_bucket = 0, album_artist_script_local_key = ''",
            [],
        )
        .unwrap();
    }
    drop(store);

    let reopened = SqliteStore::new(&db_path, SecretKey::generate().public()).unwrap();
    let conn = reopened.conn.lock().unwrap();
    let row: (i64, String, i64, String, i64, String) = conn
        .query_row(
            "SELECT title_script_bucket, title_script_local_key, \
                    artist_script_bucket, artist_script_local_key, \
                    album_script_bucket, album_script_local_key \
             FROM music LIMIT 1",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .unwrap();

    assert_eq!(row.0, 4);
    assert_eq!(row.1, "あい");
    assert_eq!(row.2, 1);
    assert_eq!(row.3, "ai");
    assert_eq!(row.4, 2);
    assert_eq!(row.5, "周专辑");
    drop(conn);
    drop(reopened);
    dir.close().unwrap();
}

#[test]
fn existing_rows_backfill_reuses_same_build_script_sort_parts_helper() {
    let (dir, db_path, store) = tmp_store();
    let music = mk("reuse", "  🎵艾", "Ａｉ", "アイ", "Ａｉ");
    store.batch_insert_music(vec![music]).unwrap();
    {
        let conn = store.conn.lock().unwrap();
        conn.execute(
            "UPDATE music SET \
                title_sort_key = '', title_script_bucket = 0, title_script_local_key = '', \
                artist_sort_key = '', artist_script_bucket = 0, artist_script_local_key = '', \
                album_sort_key = '', album_script_bucket = 0, album_script_local_key = '', \
                album_artist_sort_key = '', album_artist_script_bucket = 0, album_artist_script_local_key = ''",
            [],
        )
        .unwrap();
    }
    drop(store);

    let reopened = SqliteStore::new(&db_path, SecretKey::generate().public()).unwrap();
    let conn = reopened.conn.lock().unwrap();
    let (title_sort, title_bucket, title_local): (String, i64, String) = conn
        .query_row(
            "SELECT title_sort_key, title_script_bucket, title_script_local_key FROM music LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    let expected = crate::search::build_script_sort_parts("  🎵艾");
    assert_eq!(title_sort, expected.sort_key);
    assert_eq!(title_bucket, expected.script_bucket.as_i64());
    assert_eq!(title_local, expected.script_local_key);
    drop(conn);
    drop(reopened);
    dir.close().unwrap();
}

#[test]
fn dedup_from_meta_populates_search_keys_for_remote_rows() {
    let (dir, _db, store) = tmp_store();
    let meta = MusicMeta {
        id: test_music_id("remote-1"),
        hash: "remote-hash-1".into(),
        title: "阿专辑序曲".into(),
        artist: "阿杜".into(),
        album: "阿专辑".into(),
        album_artist: "阿杜".into(),
        origin_type: "Remote".into(),
        ..Default::default()
    };

    store.dedup_from_meta(&[meta], "endpoint-a").unwrap();

    let conn = store.conn.lock().unwrap();
    let (title_exact, title_sort, artist_exact, artist_sort): (String, String, String, String) = conn
        .query_row(
            "SELECT title_exact_key, title_sort_key, artist_exact_key, artist_sort_key FROM music WHERE hash = 'remote-hash-1'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(title_exact, crate::search::build_exact_match_key("阿专辑序曲"));
    assert!(
        title_sort.starts_with("azhuanji"),
        "unexpected title_sort: {title_sort}"
    );
    assert_eq!(artist_exact, crate::search::build_exact_match_key("阿杜"));
    assert!(artist_sort.starts_with("adu"), "unexpected artist_sort: {artist_sort}");
    drop(conn);
    drop(store);
    dir.close().unwrap();
}

#[test]
fn dedup_from_meta_persists_remote_origin_fields_for_new_rows() {
    let (dir, _db, store) = tmp_store();
    let remote_id = test_music_id("remote-origin-1");
    let meta = MusicMeta {
        id: remote_id.clone(),
        hash: "remote-origin-hash-1".into(),
        title: "远端歌曲".into(),
        artist: "远端歌手".into(),
        album: "远端专辑".into(),
        album_artist: "远端歌手".into(),
        origin_type: "Remote".into(),
        ..Default::default()
    };

    store.dedup_from_meta(&[meta], "endpoint-a").unwrap();

    let conn = store.conn.lock().unwrap();
    let (detail, origin_type, origin_endpoint_id, origin_remote_id, origin_endpoints): (
        String,
        String,
        String,
        String,
        String,
    ) = conn
        .query_row(
            "SELECT detail, origin_type, origin_endpoint_id, origin_remote_id, origin_endpoints \
             FROM music WHERE hash = 'remote-origin-hash-1'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
        )
        .unwrap();

    assert_eq!(
        serde_json::from_str::<lianyin_share::structs::music::MusicDetail>(&detail).unwrap(),
        Default::default()
    );
    assert_eq!(origin_type, "Remote");
    assert_eq!(origin_endpoint_id, "endpoint-a");
    assert_eq!(origin_remote_id, remote_id.to_string());

    let endpoints: Vec<RemoteSource> = serde_json::from_str(&origin_endpoints).unwrap();
    assert_eq!(endpoints.len(), 1);
    assert_eq!(endpoints[0].endpoint_id, "endpoint-a");
    assert_eq!(endpoints[0].remote_id, test_music_id("remote-origin-1"));

    drop(conn);
    drop(store);
    dir.close().unwrap();
}

#[test]
fn remote_search_ids_are_localized_before_playback_or_append() {
    let (dir, _db, store) = tmp_store();
    let remote_id = test_music_id("remote-search-1");
    let meta = MusicMeta {
        id: remote_id.clone(),
        hash: "remote-search-hash-1".into(),
        title: "Remote Song".into(),
        artist: "Remote Artist".into(),
        album: "Remote Album".into(),
        album_artist: "Remote Artist".into(),
        origin_type: "Remote".into(),
        ..Default::default()
    };

    store.dedup_from_meta(&[meta], "endpoint-a").unwrap();
    let localized = store
        .get_local_ids_by_remote_ids("endpoint-a", &[remote_id.as_str()])
        .unwrap();

    assert_ne!(localized.get(remote_id.as_str()), Some(&remote_id));
    assert!(localized.contains_key(remote_id.as_str()));
    drop(store);
    dir.close().unwrap();
}

#[test]
fn remote_search_alias_ids_from_same_endpoint_are_localized_via_origin_endpoints() {
    let (dir, _db, store) = tmp_store();
    let canonical_remote_id = test_music_id("remote-search-canonical");
    let subordinate_remote_id = test_music_id("remote-search-subordinate");
    let canonical_meta = MusicMeta {
        id: canonical_remote_id.clone(),
        hash: "remote-search-hash-alias".into(),
        title: "Remote Song".into(),
        artist: "Remote Artist".into(),
        album: "Remote Album".into(),
        album_artist: "Remote Artist".into(),
        origin_type: "Remote".into(),
        ..Default::default()
    };
    let subordinate_meta = MusicMeta {
        id: subordinate_remote_id.clone(),
        hash: "remote-search-hash-alias".into(),
        title: "Remote Song".into(),
        artist: "Remote Artist".into(),
        album: "Remote Album".into(),
        album_artist: "Remote Artist".into(),
        origin_type: "Remote".into(),
        ..Default::default()
    };

    store.dedup_from_meta(&[canonical_meta.clone()], "endpoint-a").unwrap();
    store
        .localize_remote_music_batch(
            "endpoint-a",
            &[crate::db::RemoteMusicLocalizationInput {
                requested_music_id: subordinate_meta.id,
                resolved_music_id: canonical_meta.id.clone(),
                meta: canonical_meta,
            }],
        )
        .unwrap();

    let localized = store
        .get_local_ids_by_remote_ids(
            "endpoint-a",
            &[canonical_remote_id.as_str(), subordinate_remote_id.as_str()],
        )
        .unwrap();

    let canonical_local = localized
        .get(canonical_remote_id.as_str())
        .expect("canonical id should localize");
    let subordinate_local = localized
        .get(subordinate_remote_id.as_str())
        .expect("subordinate id should localize");

    assert_eq!(canonical_local, subordinate_local);
    drop(store);
    dir.close().unwrap();
}

#[test]
fn remote_search_alias_ids_are_persisted_for_local_canonical_records() {
    let (dir, _db, store) = tmp_store();
    let local_music = mk(
        "local-canonical-alias",
        "Remote Song",
        "Remote Artist",
        "Remote Album",
        "Remote Artist",
    );
    let canonical_remote_id = test_music_id("local-canonical-remote");
    let subordinate_remote_id = test_music_id("local-subordinate-remote");

    store.batch_insert_music(vec![local_music.clone()]).unwrap();
    let key = lianyin_share::structs::resource::FileContentKey::from_blake3_hex(&"c".repeat(64)).unwrap();
    let observation = store
        .observe_local_resource(
            &local_music,
            lianyin_share::structs::resource::ResourceFileVersion {
                size: 0,
                modified_ns: None,
            },
        )
        .unwrap();
    store.confirm_resource_content(observation, &key).unwrap();
    store
        .dedup_from_meta(
            &[
                MusicMeta {
                    id: canonical_remote_id.clone(),
                    content_key: Some(key.clone()),
                    hash: local_music.meta.hash.clone(),
                    title: local_music.meta.title.clone(),
                    artist: local_music.meta.artist.clone(),
                    album: local_music.meta.album.clone(),
                    album_artist: local_music.meta.album_artist.clone(),
                    origin_type: "Remote".into(),
                    ..Default::default()
                },
                MusicMeta {
                    id: subordinate_remote_id.clone(),
                    content_key: Some(key.clone()),
                    hash: local_music.meta.hash.clone(),
                    title: local_music.meta.title.clone(),
                    artist: local_music.meta.artist.clone(),
                    album: local_music.meta.album.clone(),
                    album_artist: local_music.meta.album_artist.clone(),
                    origin_type: "Remote".into(),
                    ..Default::default()
                },
            ],
            "endpoint-a",
        )
        .unwrap();

    let localized = store
        .get_local_ids_by_remote_ids(
            "endpoint-a",
            &[canonical_remote_id.as_str(), subordinate_remote_id.as_str()],
        )
        .unwrap();

    assert_eq!(localized.get(canonical_remote_id.as_str()), Some(&local_music.meta.id));
    assert_eq!(
        localized.get(subordinate_remote_id.as_str()),
        Some(&local_music.meta.id)
    );
    drop(store);
    dir.close().unwrap();
}

#[test]
fn exact_music_search_matches_title_field_without_cross_field_recall() {
    let (dir, _db, store) = tmp_store();
    store
        .batch_insert_music(vec![
            mk("title-hit", "七里香", "周杰伦", "专辑", "周杰伦"),
            mk("artist-only", "别的歌", "七里香", "专辑", "七里香"),
            mk("album-only", "另一首", "歌手", "七里香", "歌手"),
        ])
        .unwrap();

    let ids: Vec<String> = store
        .search_musics_exact("qili", 0, 10, &SortField::Title, &SortOrder::Asc)
        .unwrap()
        .items
        .into_iter()
        .map(|music| music.id.to_string())
        .collect();

    assert_eq!(ids, vec![test_music_id_str("title-hit")]);
    drop(store);
    dir.close().unwrap();
}

#[test]
fn library_file_modified_sort_exact_search_queries_reject_private_file_mtime() {
    let (dir, _db, store) = tmp_store();

    let local_error = store
        .search_musics_exact("beatles", 0, 10, &SortField::FileModified, &SortOrder::Desc)
        .expect_err("private file mtime must not enter local exact search");
    let public_error = store
        .search_public_shared_musics_exact("beatles", 0, 10, &SortField::FileModified, &SortOrder::Desc)
        .expect_err("private file mtime must not enter public exact search");

    assert!(local_error.to_string().contains("music search sort is not supported"));
    assert!(public_error.to_string().contains("music search sort is not supported"));
    drop(store);
    dir.close().unwrap();
}

#[test]
fn exact_album_search_matches_album_field_only() {
    let (dir, _db, store) = tmp_store();
    store
        .batch_insert_music(vec![
            mk("album-hit", "歌", "歌手", "七里香", "周杰伦"),
            mk("title-only", "七里香", "歌手", "别的专辑", "歌手"),
            mk("artist-only", "歌", "七里香", "也不是", "七里香"),
        ])
        .unwrap();

    let albums: Vec<String> = store
        .search_albums("qili", 0, 10, &AlbumSortField::Name, &SortOrder::Asc)
        .unwrap()
        .items
        .into_iter()
        .map(|album| album.album)
        .collect();

    assert_eq!(albums, vec!["七里香"]);
    drop(store);
    dir.close().unwrap();
}

#[test]
fn exact_artist_search_matches_artist_field_only() {
    let (dir, _db, store) = tmp_store();
    store
        .batch_insert_music(vec![
            mk("artist-hit", "歌", "ヒカル", "专辑", "ヒカル"),
            mk("title-only", "ヒカル", "别的歌手", "专辑", "别的歌手"),
            mk("album-only", "歌", "歌手", "ヒカル", "歌手"),
        ])
        .unwrap();

    let artists: Vec<String> = store
        .search_artists("ひか", 0, 10, &ArtistSortField::Name, &SortOrder::Asc)
        .unwrap()
        .items
        .into_iter()
        .map(|artist| artist.artist)
        .collect();

    assert_eq!(artists, vec!["ヒカル"]);
    drop(store);
    dir.close().unwrap();
}

#[test]
fn exact_search_supports_accent_fold_and_rejects_reordered_tokens() {
    let (dir, _db, store) = tmp_store();
    store
        .batch_insert_music(vec![
            mk("accent", "Halo", "Beyoncé", "I Am", "Beyoncé"),
            mk("ordered", "Love Story", "Taylor Swift", "Fearless", "Taylor Swift"),
        ])
        .unwrap();

    let artists: Vec<String> = store
        .search_artists("beyonce", 0, 10, &ArtistSortField::Name, &SortOrder::Asc)
        .unwrap()
        .items
        .into_iter()
        .map(|artist| artist.artist)
        .collect();
    assert_eq!(artists, vec!["Beyoncé"]);

    let ids: Vec<String> = store
        .search_musics_exact("story love", 0, 10, &SortField::Title, &SortOrder::Asc)
        .unwrap()
        .items
        .into_iter()
        .map(|music| music.id.to_string())
        .collect();
    assert!(
        ids.is_empty(),
        "reordered tokens must not match exact title prefix: {ids:?}"
    );
    drop(store);
    dir.close().unwrap();
}

#[test]
fn chinese_title_sort_uses_pinyin_order() {
    let (dir, _db, store) = tmp_store();
    store
        .batch_insert_music(vec![
            mk("zhou", "周杰伦", "歌手", "专辑", "歌手"),
            mk("a", "阿杜", "歌手", "专辑", "歌手"),
        ])
        .unwrap();

    let ids: Vec<String> = store
        .query_library_musics("", None, 10, &SortField::Title, &SortOrder::Asc, true, true)
        .unwrap()
        .items
        .into_iter()
        .map(|music| music.id.to_string())
        .collect();

    assert_eq!(ids, vec![test_music_id_str("a"), test_music_id_str("zhou")]);
    drop(store);
    dir.close().unwrap();
}

#[test]
fn chinese_artist_sort_uses_pinyin_order() {
    let (dir, _db, store) = tmp_store();
    store
        .batch_insert_music(vec![
            mk("zhou", "歌", "周杰伦", "专辑", "周杰伦"),
            mk("a", "歌", "阿杜", "专辑", "阿杜"),
        ])
        .unwrap();

    let ids: Vec<String> = store
        .query_library_musics("", None, 10, &SortField::Artist, &SortOrder::Asc, true, true)
        .unwrap()
        .items
        .into_iter()
        .map(|music| music.id.to_string())
        .collect();

    assert_eq!(ids, vec![test_music_id_str("a"), test_music_id_str("zhou")]);
    drop(store);
    dir.close().unwrap();
}

#[test]
fn library_title_sort_keeps_same_phonetic_bucket_contiguous_across_scripts() {
    let (dir, _db, store) = tmp_store();
    store
        .batch_insert_music(vec![
            mk("kata", "アイ", "歌手", "专辑", "歌手"),
            mk("han", "艾", "歌手", "专辑", "歌手"),
            mk("latin", "Ai", "歌手", "专辑", "歌手"),
            mk("hira", "あい", "歌手", "专辑", "歌手"),
        ])
        .unwrap();

    let ids: Vec<String> = store
        .query_library_musics("", None, 10, &SortField::Title, &SortOrder::Asc, true, true)
        .unwrap()
        .items
        .into_iter()
        .map(|music| music.id.to_string())
        .collect();

    assert_eq!(
        ids,
        vec![
            test_music_id_str("latin"),
            test_music_id_str("han"),
            test_music_id_str("hira"),
            test_music_id_str("kata"),
        ]
    );
    drop(store);
    dir.close().unwrap();
}

#[test]
fn explicit_list_title_sort_uses_global_text_sort_contract() {
    let (dir, _db, store) = tmp_store();
    let list = explicit_list("list-sort", "Test List");
    store
        .batch_insert_music(vec![
            mk("kata-list", "アイ", "歌手", "专辑", "歌手"),
            mk("han-list", "艾", "歌手", "专辑", "歌手"),
            mk("latin-list", "Ai", "歌手", "专辑", "歌手"),
        ])
        .unwrap();
    store
        .create_music_list_tx(
            &list,
            &[
                test_music_id("kata-list"),
                test_music_id("han-list"),
                test_music_id("latin-list"),
            ],
        )
        .unwrap();

    let ids: Vec<String> = store
        .query_list_tracks(&list.id, 0, 10, Some(&SortField::Title), Some(&SortOrder::Asc))
        .unwrap()
        .items
        .into_iter()
        .map(|music| music.id.to_string())
        .collect();

    assert_eq!(
        ids,
        vec![
            test_music_id_str("latin-list"),
            test_music_id_str("han-list"),
            test_music_id_str("kata-list"),
        ]
    );
    drop(store);
    dir.close().unwrap();
}

#[test]
fn reorder_list_musics_title_sort_uses_global_text_sort_contract() {
    let (dir, _db, store) = tmp_store();
    let list = explicit_list("list-reorder", "Reorder List");
    store
        .batch_insert_music(vec![
            mk("kata-reorder", "アイ", "歌手", "专辑", "歌手"),
            mk("han-reorder", "艾", "歌手", "专辑", "歌手"),
            mk("latin-reorder", "Ai", "歌手", "专辑", "歌手"),
        ])
        .unwrap();
    store
        .create_music_list_tx(
            &list,
            &[
                test_music_id("kata-reorder"),
                test_music_id("han-reorder"),
                test_music_id("latin-reorder"),
            ],
        )
        .unwrap();

    store
        .reorder_list_musics(&list.id, &SortField::Title, &SortOrder::Asc)
        .unwrap();

    let ids: Vec<String> = store
        .get_list_music_ids(&list.id)
        .unwrap()
        .into_iter()
        .map(|id| id.to_string())
        .collect();

    assert_eq!(
        ids,
        vec![
            test_music_id_str("latin-reorder"),
            test_music_id_str("han-reorder"),
            test_music_id_str("kata-reorder"),
        ]
    );
    drop(store);
    dir.close().unwrap();
}

#[test]
fn duration_sort_uses_title_contract_as_row_fallback() {
    let (dir, _db, store) = tmp_store();
    let mut han = mk("duration-han", "艾", "歌手", "专辑", "歌手");
    han.meta.duration_ms = 123_000;
    let mut latin = mk("duration-latin", "Ai", "歌手", "专辑", "歌手");
    latin.meta.duration_ms = 123_000;
    store.batch_insert_music(vec![han, latin]).unwrap();

    let ids: Vec<String> = store
        .query_library_musics("", None, 10, &SortField::Duration, &SortOrder::Asc, true, true)
        .unwrap()
        .items
        .into_iter()
        .map(|music| music.id.to_string())
        .collect();

    assert_eq!(
        ids[..2],
        [test_music_id_str("duration-latin"), test_music_id_str("duration-han")]
    );
    drop(store);
    dir.close().unwrap();
}

#[test]
fn album_name_sort_uses_global_script_aware_contract() {
    let (dir, _db, store) = tmp_store();
    store
        .batch_insert_music(vec![
            mk("album-kata", "歌", "歌手", "アイ", "歌手"),
            mk("album-han", "歌", "歌手", "艾", "歌手"),
            mk("album-latin", "歌", "歌手", "Ai", "歌手"),
            mk("album-hira", "歌", "歌手", "あい", "歌手"),
        ])
        .unwrap();

    let albums: Vec<String> = store
        .query_albums("", 0, 10, true, &AlbumSortField::Name, &SortOrder::Asc)
        .unwrap()
        .items
        .into_iter()
        .map(|album| album.album)
        .collect();

    assert_eq!(albums, vec!["Ai", "艾", "あい", "アイ"]);
    drop(store);
    dir.close().unwrap();
}

#[test]
fn complete_source_materialization_preserves_current_sort_descriptor() {
    let (dir, _db, store) = tmp_store();
    create_local_library(&store, "lib-1", "Main Library");

    let mut han = mk("complete-han", "艾", "歌手", "专辑", "歌手");
    han.private.library_id = Some("lib-1".into());
    let mut latin = mk("complete-latin", "Ai", "歌手", "专辑", "歌手");
    latin.private.library_id = Some("lib-1".into());
    let mut kata = mk("complete-kata", "アイ", "歌手", "专辑", "歌手");
    kata.private.library_id = Some("lib-1".into());
    store.batch_insert_music(vec![kata, han, latin]).unwrap();

    let descriptor = CompleteSourceDescriptor::Library {
        library_id: "lib-1".into(),
        include_children: false,
        play_scope: LibraryPlayScope::Directory,
        sort: SourceSortDescriptor {
            field: SortField::Title,
            order: SortOrder::Asc,
        },
        visible_music_ids_hint: vec![test_music_id("complete-kata")],
    };

    let ids: Vec<String> = store
        .resolve_complete_source_music_ids(&descriptor)
        .unwrap()
        .into_iter()
        .map(|id| id.to_string())
        .collect();

    assert_eq!(
        ids,
        vec![
            test_music_id_str("complete-latin"),
            test_music_id_str("complete-han"),
            test_music_id_str("complete-kata"),
        ]
    );
    drop(store);
    dir.close().unwrap();
}

#[test]
fn album_detail_and_complete_source_share_album_identity_and_disc_track_order() {
    let (dir, _db, store) = tmp_store();
    let mut disc_two_track_one = mk("album-d2t1", "Disc 2 Track 1", "Singer", "Shared Name", "Artist A");
    disc_two_track_one.meta.disc_number = 2;
    disc_two_track_one.meta.track_number = 1;
    let mut disc_one_track_two = mk("album-d1t2", "Disc 1 Track 2", "Singer", "Shared Name", "Artist A");
    disc_one_track_two.meta.disc_number = 1;
    disc_one_track_two.meta.track_number = 2;
    let mut disc_one_track_one = mk("album-d1t1", "Disc 1 Track 1", "Singer", "Shared Name", "Artist A");
    disc_one_track_one.meta.disc_number = 1;
    disc_one_track_one.meta.track_number = 1;
    let mut other_album_artist = mk("album-other-artist", "Other", "Singer", "Shared Name", "Artist B");
    other_album_artist.meta.disc_number = 1;
    other_album_artist.meta.track_number = 1;
    store
        .batch_insert_music(vec![
            disc_two_track_one,
            other_album_artist,
            disc_one_track_two,
            disc_one_track_one,
        ])
        .unwrap();

    let displayed_ids: Vec<MusicId> = store
        .query_album_tracks("Shared Name", "Artist A")
        .unwrap()
        .into_iter()
        .map(|track| track.id)
        .collect();
    let descriptor = CompleteSourceDescriptor::Album {
        catalog: None,
        album_name: "Shared Name".into(),
        album_artist: Some("Artist A".into()),
        sort: SourceSortDescriptor {
            field: SortField::Album,
            order: SortOrder::Asc,
        },
        visible_music_ids_hint: Vec::new(),
    };
    let queue_ids = store.resolve_complete_source_music_ids(&descriptor).unwrap();
    let expected = vec![
        test_music_id("album-d1t1"),
        test_music_id("album-d1t2"),
        test_music_id("album-d2t1"),
    ];

    assert_eq!(displayed_ids, expected);
    assert_eq!(queue_ids, displayed_ids);
    drop(store);
    dir.close().unwrap();
}

#[test]
fn album_artist_local_scope_excludes_fileless_rows_while_catalog_search_includes_them() {
    let (dir, _db, store) = tmp_store();
    let file_backed = mk(
        "local-scope-file-backed",
        "Scope Song",
        "Scope Artist",
        "Scope Album",
        "Scope Artist",
    );
    let mut fileless_same_group = mk(
        "local-scope-fileless-same-group",
        "Scope Metadata",
        "Scope Artist",
        "Scope Album",
        "Scope Artist",
    );
    fileless_same_group.private.local_path.clear();
    let mut fileless_only_album = mk(
        "local-scope-fileless-only-album",
        "Scope Metadata Album Song",
        "Scope Metadata Artist",
        "Scope Metadata Album",
        "Scope Metadata Artist",
    );
    fileless_only_album.private.local_path.clear();
    store
        .batch_insert_music(vec![file_backed, fileless_same_group, fileless_only_album])
        .unwrap();

    let local_albums = store
        .query_albums("", 0, 1, true, &AlbumSortField::Name, &SortOrder::Asc)
        .unwrap();
    assert_eq!(local_albums.total, 1);
    assert!(!local_albums.has_more);
    assert_eq!(
        local_albums
            .items
            .iter()
            .map(|album| album.album.as_str())
            .collect::<Vec<_>>(),
        ["Scope Album"]
    );

    let local_artists = store
        .query_artists("", 0, 1, true, &ArtistSortField::Name, &SortOrder::Asc)
        .unwrap();
    assert_eq!(local_artists.total, 1);
    assert!(!local_artists.has_more);
    assert_eq!(
        local_artists
            .items
            .iter()
            .map(|artist| artist.artist.as_str())
            .collect::<Vec<_>>(),
        ["Scope Artist"]
    );

    let searched_albums = store
        .search_albums("scope", 0, 2, &AlbumSortField::Name, &SortOrder::Asc)
        .unwrap();
    assert_eq!(searched_albums.total, 2);
    let searched_artists = store
        .search_artists("scope", 0, 2, &ArtistSortField::Name, &SortOrder::Asc)
        .unwrap();
    assert_eq!(searched_artists.total, 2);
    assert_eq!(
        searched_albums
            .items
            .iter()
            .find(|album| album.album == "Scope Album")
            .unwrap()
            .track_count,
        2
    );
    assert_eq!(
        searched_artists
            .items
            .iter()
            .find(|artist| artist.artist == "Scope Artist")
            .unwrap()
            .track_count,
        2
    );

    let album_tracks = store.query_album_tracks("Scope Album", "Scope Artist").unwrap();
    assert_eq!(
        album_tracks.iter().map(|track| track.id.clone()).collect::<Vec<_>>(),
        [test_music_id("local-scope-file-backed")]
    );
    let artist_tracks = store.query_artist_tracks("Scope Artist").unwrap();
    assert_eq!(
        artist_tracks.iter().map(|track| track.id.clone()).collect::<Vec<_>>(),
        [test_music_id("local-scope-file-backed")]
    );
    assert_eq!(local_albums.items[0].track_count, 1);
    assert_eq!(local_albums.items[0].track_count as usize, album_tracks.len());
    assert_eq!(local_artists.items[0].track_count, 1);
    assert_eq!(local_artists.items[0].track_count as usize, artist_tracks.len());

    let album_descriptor = CompleteSourceDescriptor::Album {
        catalog: None,
        album_name: "Scope Album".into(),
        album_artist: Some("Scope Artist".into()),
        sort: SourceSortDescriptor {
            field: SortField::Album,
            order: SortOrder::Asc,
        },
        visible_music_ids_hint: Vec::new(),
    };
    let artist_descriptor = CompleteSourceDescriptor::Artist {
        catalog: None,
        artist_name: "Scope Artist".into(),
        sort: SourceSortDescriptor {
            field: SortField::Album,
            order: SortOrder::Asc,
        },
        visible_music_ids_hint: Vec::new(),
    };
    assert_eq!(
        store.resolve_complete_source_music_ids(&album_descriptor).unwrap(),
        [test_music_id("local-scope-file-backed")]
    );
    assert_eq!(
        store.resolve_complete_source_music_ids(&artist_descriptor).unwrap(),
        [test_music_id("local-scope-file-backed")]
    );

    drop(store);
    dir.close().unwrap();
}

#[test]
fn album_artist_local_scope_contract_counts_album_artist_identity_for_local_artists() {
    let (dir, _db, store) = tmp_store();
    store
        .batch_insert_music(vec![
            mk("artist-identity-a", "Same Album A", "Split Artist", "A\\0B", "C"),
            mk("artist-identity-b", "Same Album B", "Split Artist", "A", "B\\0C"),
        ])
        .unwrap();

    let albums = store
        .query_albums("", 0, 1, true, &AlbumSortField::Name, &SortOrder::Asc)
        .unwrap();
    assert_eq!(albums.total, 2);
    assert!(albums.has_more);
    assert_eq!(albums.items.len(), 1);

    let artists = store
        .query_artists("", 0, 1, true, &ArtistSortField::Name, &SortOrder::Asc)
        .unwrap();
    assert_eq!(artists.total, 3);
    assert!(artists.has_more);

    let searched = store
        .search_artists("split", 0, 1, &ArtistSortField::Name, &SortOrder::Asc)
        .unwrap();
    assert_eq!(searched.total, 1);
    assert!(!searched.has_more);
    assert_eq!(searched.items[0].artist, "Split Artist");
    assert_eq!(
        searched.items[0].album_count, 2,
        "card counts include participation releases visible in the detail"
    );

    let tracks = store.query_artist_tracks("Split Artist").unwrap();
    let album_identities: HashSet<_> = tracks
        .iter()
        .map(|track| (track.album.clone(), track.album_artist.clone()))
        .collect();
    assert_eq!(album_identities.len(), 2);
    drop(store);
    dir.close().unwrap();
}

#[test]
fn remote_library_complete_source_resolves_from_workspace_snapshot() {
    let (dir, _db, store) = tmp_store();
    store
        .batch_insert_music(vec![
            mk("remote-browse-a", "私奔", "歌手A", "专辑A", "歌手A"),
            mk("remote-browse-b", "青花", "歌手B", "专辑B", "歌手B"),
        ])
        .unwrap();

    let queue = MusicList {
        id: "remote-browse-queue".to_string(),
        kind: ListKind::Queue,
        name: "remote-browse-queue".to_string(),
        source_type: SourceType::RemoteLibraryWorkspaceSnapshot,
        source_filter: Some(serde_json::json!({
            "endpoint_id": "endpoint-a",
            "library_id": "library-a",
            "include_children": false,
            "play_scope": "directory",
            "sort": {
                "field": "title",
                "order": "asc",
            },
        })),
        ..Default::default()
    };
    store.create_music_list(&queue).unwrap();
    store
        .list_music_replace_all(
            &queue.id,
            &[test_music_id("remote-browse-b"), test_music_id("remote-browse-a")],
        )
        .unwrap();

    let descriptor = CompleteSourceDescriptor::RemoteLibrary {
        endpoint_id: "endpoint-a".into(),
        library_id: "library-a".into(),
        library_name: "远端库A".into(),
        include_children: false,
        play_scope: LibraryPlayScope::Directory,
        sort: SourceSortDescriptor {
            field: SortField::Title,
            order: SortOrder::Asc,
        },
        visible_tracks: vec![],
    };

    let ids: Vec<String> = store
        .resolve_complete_source_music_ids(&descriptor)
        .unwrap()
        .into_iter()
        .map(|id| id.to_string())
        .collect();

    assert_eq!(
        ids,
        vec![
            test_music_id_str("remote-browse-b"),
            test_music_id_str("remote-browse-a"),
        ]
    );
    drop(store);
    dir.close().unwrap();
}

#[test]
fn kana_sort_is_stable_for_japanese_names() {
    let (dir, _db, store) = tmp_store();
    store
        .batch_insert_music(vec![
            mk("kata", "歌", "ヒカル", "ヒカル", "ヒカル"),
            mk("hira", "歌", "ひかる", "ひかる", "ひかる"),
        ])
        .unwrap();

    let artists: Vec<String> = store
        .query_artists("", 0, 10, true, &ArtistSortField::Name, &SortOrder::Asc)
        .unwrap()
        .items
        .into_iter()
        .map(|artist| artist.artist)
        .collect();

    assert_eq!(artists, vec!["ひかる", "ヒカル"]);
    drop(store);
    dir.close().unwrap();
}

#[test]
fn album_name_sort_uses_sort_key() {
    let (dir, _db, store) = tmp_store();
    store
        .batch_insert_music(vec![
            mk("zhou", "歌", "歌手", "周专辑", "歌手"),
            mk("a", "歌", "歌手", "阿专辑", "歌手"),
        ])
        .unwrap();

    let albums: Vec<String> = store
        .query_albums("", 0, 10, true, &AlbumSortField::Name, &SortOrder::Asc)
        .unwrap()
        .items
        .into_iter()
        .map(|album| album.album)
        .collect();

    assert_eq!(albums, vec!["阿专辑", "周专辑"]);
    drop(store);
    dir.close().unwrap();
}

#[test]
fn multilang_search_matrix() {
    let (dir, db_path, store) = tmp_store();
    seed(&store);

    // 1. zjl → 周杰伦
    let r = search(&store, "zjl");
    assert!(
        r.iter().any(|id| [
            test_music_id_str("m1"),
            test_music_id_str("m2"),
            test_music_id_str("m3")
        ]
        .contains(id)),
        "zjl 命中周杰伦: {r:?}"
    );

    // 2. zhou → 周杰伦相关
    let r = search(&store, "zhou");
    assert!(
        r.iter().any(|id| [
            test_music_id_str("m1"),
            test_music_id_str("m2"),
            test_music_id_str("m3")
        ]
        .contains(id)),
        "zhou: {r:?}"
    );

    // 3. zhoujielun → 周杰伦
    let r = search(&store, "zhoujielun");
    assert!(
        r.iter().any(|id| [
            test_music_id_str("m1"),
            test_music_id_str("m2"),
            test_music_id_str("m3")
        ]
        .contains(id)),
        "zhoujielun: {r:?}"
    );

    // 4. Beyonce（无变音符）→ Beyoncé
    let r = search(&store, "Beyonce");
    assert!(r.contains(&test_music_id_str("m5")), "Beyonce→Beyoncé: {r:?}");

    // 5. Beyoncé（带变音符）→ 同上
    let r = search(&store, "Beyoncé");
    assert!(r.contains(&test_music_id_str("m5")), "Beyoncé: {r:?}");

    // 6. bangtan → 방탄소년단（写入侧 deunicode 后含 bangtan）
    let r = search(&store, "bangtan");
    assert!(r.contains(&test_music_id_str("m7")), "bangtan→방탄: {r:?}");

    // 7. 重庆 → m4（多音字 OR）
    let r = search(&store, "重庆");
    assert!(r.contains(&test_music_id_str("m4")), "重庆: {r:?}");

    // 8. 单字 重 → m4/m13（两种读音都召回）
    let r = search(&store, "重");
    assert!(
        r.contains(&test_music_id_str("m4")) && r.contains(&test_music_id_str("m13")),
        "重: {r:?}"
    );

    // 9. 单字 周 → 周杰伦 行（单 CJK 无 *，精确）
    let r = search(&store, "周");
    assert!(
        r.iter().any(|id| [
            test_music_id_str("m1"),
            test_music_id_str("m2"),
            test_music_id_str("m3")
        ]
        .contains(id)),
        "周: {r:?}"
    );

    // 10. 跨段 AND：`周 七` 命中 m1（同时含"周"和"七"）
    let r = search(&store, "周 七");
    assert!(r.contains(&test_music_id_str("m1")), "周 七 AND: {r:?}");

    // 11. love → 英文 love 行
    let r = search(&store, "love");
    assert!(
        r.contains(&test_music_id_str("m8")) && r.contains(&test_music_id_str("m6")),
        "love: {r:?}"
    );

    // 12. eyon 子串 → ❌ Beyoncé（prefix-only 已知限制）
    let r = search(&store, "eyon");
    assert!(
        !r.contains(&test_music_id_str("m5")),
        "eyon 子串不应命中 Beyoncé: {r:?}"
    );

    // 13. `*`（FTS 特殊字符，normalize_query 剔除后空）→ 空结果
    let r = search(&store, "*");
    assert!(r.is_empty(), "* 返回空: {r:?}");

    // 14. `AND`（关键字作为用户输入）→ AND 会被识别为 Latin 段，匹配 "and"* 前缀
    //     这里只验证不 panic、不爆错；可能命中/不命中取决于数据。
    let _ = search(&store, "AND");

    // 15. 纯 emoji → 无可识别段 → 空
    let r = search(&store, "🎵🎶");
    assert!(r.is_empty(), "emoji 应空: {r:?}");

    // 16. 空串 → 空结果
    let r = search(&store, "");
    assert!(r.is_empty(), "空串: {r:?}");

    // 17. 超长（>MAX_KEYWORD_CHARS 由上层截断；此处直接给 300 字验证不 panic）
    let long_q = "x".repeat(300);
    let _ = search(&store, &long_q);

    // 18. 用户输入含引号 → 不 panic（fts5_quote 内部做 "" 转义）
    let _ = search(&store, r#"Hey "Jude""#);

    // 19. 标题精确单词 yesterday（小写）→ Beatles
    let r = search(&store, "yesterday");
    assert!(r.contains(&test_music_id_str("m9")), "yesterday: {r:?}");

    // 20. 前缀 yester → Beatles（unicode61 prefix 索引）
    let r = search(&store, "yester");
    assert!(r.contains(&test_music_id_str("m9")), "yester (prefix): {r:?}");

    drop(store);
    dir.close().unwrap();
    let _ = db_path;
}

/// 回归：bm25 权重 10/6/4/3 —— 关键词命中 title 的行应排在仅命中 album/artist 的行之前。
#[test]
fn search_results_are_bm25_ordered() {
    let (dir, _db, store) = tmp_store();
    // title 含 "橘子" 的 id=hi，album 含 "橘子" 的 id=lo。bm25(10,6,4,3) 下 hi 应靠前。
    let fixtures = vec![
        mk("lo", "其他歌", "张三", "橘子专辑", "张三"),
        mk("hi", "橘子汽水", "李四", "别的专辑", "李四"),
    ];
    store.batch_insert_music(fixtures).unwrap();
    store.rebuild_fts_index().unwrap();

    let r = search(&store, "橘子");
    assert_eq!(r.len(), 2, "两行都应命中: {r:?}");
    assert_eq!(r[0], test_music_id_str("hi"), "title 命中应排首位 (bm25 权重): {r:?}");
    assert_eq!(r[1], test_music_id_str("lo"));

    drop(store);
    dir.close().unwrap();
}

/// 验证 DELETE trigger：写入后 MATCH 命中，删除后不再命中
#[test]
fn fts_delete_trigger_removes_entry() {
    let (dir, _db, store) = tmp_store();
    let m = mk("del1", "一首测试歌", "测试艺人", "测试专辑", "测试艺人");
    store.batch_insert_music(vec![m]).unwrap();
    store.rebuild_fts_index().unwrap();

    let r = search(&store, "测试艺人");
    assert!(r.contains(&test_music_id_str("del1")), "插入后应命中");

    store.delete_music_by_ids(&[test_music_id_str("del1")]).unwrap();

    let r = search(&store, "测试艺人");
    assert!(!r.contains(&test_music_id_str("del1")), "删除后不应命中");

    drop(store);
    dir.close().unwrap();
}

/// Representative user queries: complete native fragments, words and expansions.
#[test]
fn catalog_search_original_coverage_digits_and_ranking() {
    let (_dir, _db, store) = tmp_store();
    let fixtures = vec![
        mk("native-name", "周杰伦", "Solo", "Names", "Solo"),
        mk("partial-name", "周", "Solo", "Names", "Solo"),
        mk("repeated", "哈哈", "Solo", "Names", "Solo"),
        mk("single-repeat", "哈", "Solo", "Names", "Solo"),
        mk("phrase", "Love Story", "Solo", "Pop", "Solo"),
        mk("reverse", "Story Love", "Solo", "Pop", "Solo"),
        mk("missing-word", "Love", "Solo", "Pop", "Solo"),
        mk("numeric", "Love 1989", "Solo", "21", "Solo"),
        mk("other-year", "Love 1990", "Solo", "22", "Solo"),
        mk("han-year", "周1989", "Solo", "Years", "Solo"),
        mk("other-han-year", "周1990", "Solo", "Years", "Solo"),
        mk("cyrillic", "Привет мир", "Solo", "World", "Solo"),
        mk("greek", "Καλημέρα", "Solo", "World", "Solo"),
        mk("kana", "ヒカル", "Solo", "World", "Solo"),
        mk("hangul", "방탄소년단", "Solo", "World", "Solo"),
        mk("latin-native", "zhoujielun", "Solo", "Names", "Solo"),
    ];
    store.batch_insert_music(fixtures).unwrap();
    for (keyword, expected) in [
        ("周杰伦", "native-name"),
        ("哈哈", "repeated"),
        ("Love 1989", "numeric"),
        ("１９８９", "numeric"),
        ("21", "numeric"),
        ("周1989", "han-year"),
        ("Привет", "cyrillic"),
        ("Καλημέρα", "greek"),
        ("ひかる", "kana"),
        ("hikaru", "kana"),
        ("방탄", "hangul"),
    ] {
        let results = search(&store, keyword);
        assert!(results.contains(&test_music_id_str(expected)), "{keyword}: {results:?}");
    }
    for (keyword, excluded) in [
        ("周杰伦", "partial-name"),
        ("哈哈", "single-repeat"),
        ("Love 1989", "other-year"),
        ("周1989", "other-han-year"),
    ] {
        assert!(
            !search(&store, keyword).contains(&test_music_id_str(excluded)),
            "partial match: {keyword}"
        );
    }
    let words = search(&store, "Love Story");
    assert_eq!(words, vec![test_music_id_str("phrase"), test_music_id_str("reverse")]);
    let latin = search(&store, "zhoujielun");
    assert_eq!(latin[0], test_music_id_str("latin-native"));
    assert!(latin.contains(&test_music_id_str("native-name")));
    assert!(search(&store, "zjl").contains(&test_music_id_str("native-name")));
    // Literal input still uses the production SQL parser, not a string-shape assertion.
    for keyword in ["*", "🎵🎶", "!!!"] {
        assert!(search(&store, keyword).is_empty());
    }
    let _ = search(&store, r#"Love "Story""#);
    let _ = search(&store, "AND");
}

#[test]
fn catalog_search_shared_ranking_is_scoped_and_stable_before_truncation() {
    let (_dir, _db, store) = tmp_store();
    create_scoped_library(&store, "visible", "Visible", true, true, false, true, None, None);
    create_local_library(&store, "private", "Private");
    let mut fixtures = vec![
        mk("shared-phrase", "Love Story", "Solo", "Pop", "Solo"),
        mk("shared-reverse", "Story Love", "Solo", "Pop", "Solo"),
        mk("private-phrase", "Love Story", "Solo", "Pop", "Solo"),
    ];
    for (index, music) in fixtures.iter_mut().enumerate() {
        music.private.library_id = Some(if index == 2 { "private" } else { "visible" }.into());
    }
    store.batch_insert_music(fixtures).unwrap();
    let first = store.search_public_shared_musics("Love Story", 0, 1).unwrap();
    assert_eq!(first.total, 2);
    assert!(first.has_more);
    assert_eq!(first.items[0].id, test_music_id("shared-phrase"));
    assert_eq!(
        store.search_public_shared_musics("Love Story", 1, 1).unwrap().items[0].id,
        test_music_id("shared-reverse")
    );
    assert_eq!(
        store.search_public_shared_musics("Love Story", 0, 1).unwrap().items[0].id,
        first.items[0].id
    );
}

#[test]
fn catalog_search_storage_cap_preserves_total_and_stable_window() {
    let (_dir, _db, store) = tmp_store();
    let count = 2001_u32; // Independent expected: the accepted single-request cap is 2000.
    let mut fixtures = Vec::new();
    let mut expected = Vec::new();
    for _ in 0..count {
        let mut music = mk("capped", "Limited", "Solo", "Pop", "Solo");
        music.meta.id = MusicId::new();
        music.private.local_path.clear();
        expected.push(music.meta.id.clone());
        fixtures.push(music);
    }
    store.batch_insert_music(fixtures).unwrap();
    expected.sort();
    let page = store.search_musics("Limited", 0, u32::MAX).unwrap();
    assert_eq!(page.total, u64::from(count));
    assert!(page.has_more);
    assert_eq!(
        page.items.iter().map(|item| item.id.clone()).collect::<Vec<_>>(),
        expected[..2000]
    );
    let empty = store.search_musics("Limited", 0, 0).unwrap();
    assert!(empty.items.is_empty());
    assert_eq!(empty.total, page.total);
    assert!(empty.has_more);
}
