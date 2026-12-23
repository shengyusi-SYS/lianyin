use super::*;
use rusqlite::StatementStatus;

#[test]
fn catalog_scope_lookup_work_does_not_multiply_releases_by_tracks() -> Result<()> {
    // T1: count SQLite work, independent of wall time, cache warmth and host load.
    // One release per track exposes a repeated scan even on a small catalog.
    fn steps(size: i64) -> Result<[i32; 3]> {
        let mut conn = Connection::open_in_memory()?;
        crate::db::sqlite_store::migrations().to_latest(&mut conn)?;
        conn.execute(
            "WITH RECURSIVE ids(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM ids WHERE i<?1)
             INSERT INTO music(id) SELECT printf('%08x-0000-4000-8000-%012x',i,i) FROM ids",
            [size],
        )?;
        // Both libraries contain the same files. Half of the first library
        // still has pre-position links. Only the new one names every member.
        conn.execute_batch(
            "INSERT INTO library(id) VALUES('collection'),('mirror');
             INSERT INTO catalog_library_member(library_id,music_id)
                 SELECT l.id,m.id FROM library l CROSS JOIN music m;
             INSERT INTO catalog_position_member(id,issuer,original_id,reference_id,music_id,evidence,revision,position_id)
                 SELECT rowid*2,'a',id,id,id,'{}',1,rowid*2 FROM music
                 UNION ALL SELECT rowid*2+1,'b',id,id,id,'{}',1,rowid*2 FROM music;
             INSERT INTO catalog_position_library(library_id,music_id,member_id)
                 SELECT 'collection',id,rowid*2 FROM music WHERE rowid%2=1
                 UNION ALL SELECT 'mirror',id,rowid*2+1 FROM music;
             INSERT INTO catalog_object(id,kind) SELECT id,'release' FROM music;
             INSERT INTO catalog_object_member(object_id,music_id,namespace,role,name,exact_key,sort_key,script_bucket,script_local_key)
                 SELECT id,id,'release','release',id,id,id,0,id FROM music;
             ANALYZE;",
        )?;
        let scope = CatalogViewScope {
            personal: true,
            ..Default::default()
        };
        let (cte, _) = directory_cte(&scope, false, None, DirectorySelection::All, None);
        let measure = |sql: &str| -> Result<i32> {
            let mut stmt = conn.prepare(sql)?;
            assert_eq!(stmt.query_row([], |r| r.get::<_, i64>(0))?, size);
            Ok(stmt.get_status(StatementStatus::VmStep))
        };
        Ok([
            measure(&format!("{cte} SELECT COUNT(*) FROM directory"))?,
            measure("SELECT music_count FROM catalog_library_summary WHERE id='collection'")?,
            measure(
                "SELECT COUNT(DISTINCT position_id) FROM catalog_track_selection
                 WHERE id IN (SELECT member_id FROM catalog_position_library WHERE library_id='mirror')
                   AND length(members)>0",
            )?,
        ])
    }

    // 4x the inputs permits sorting/index overhead, but not a 16x cross product.
    let small = steps(128)?;
    let large = steps(512)?;
    for ((a, b), name) in small
        .into_iter()
        .zip(large)
        .zip(["releases", "library count", "positions"])
    {
        eprintln!("{name} vm_steps_128={a} vm_steps_512={b}");
        assert!(b < 8 * a, "{name}: 4x input grew from {a} to {b} SQLite steps");
    }
    Ok(())
}
