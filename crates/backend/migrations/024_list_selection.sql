-- Local handles belong to individual occurrences. They are never sent to a peer.
-- Existing entries keep their raw music_id; no migration from a display row.
ALTER TABLE list_music ADD COLUMN position_member_id INTEGER
    REFERENCES catalog_position_member(id) ON DELETE SET NULL;
CREATE INDEX idx_list_music_position ON list_music(position_member_id) WHERE position_member_id IS NOT NULL;

-- A scope refers to a path, never all the releases of its file. Keep a raw
-- member readable during backfill or when no original entry was supplied.
CREATE VIEW catalog_library_entry AS
SELECT m.library_id,m.music_id,a.member_id
  FROM catalog_library_member m
  LEFT JOIN catalog_position_library a ON a.library_id=m.library_id AND a.music_id=m.music_id
 WHERE NOT EXISTS(SELECT 1 FROM external_library_scope s WHERE s.library_id=m.library_id)
UNION ALL
SELECT r.library_id,r.music_id,a.member_id
  FROM current_local_resource r
  LEFT JOIN catalog_position_local a ON a.instance_id=r.id AND r.continuity_pending=0
 WHERE r.library_id IS NOT NULL AND r.retention<>'cache' AND r.music_id IS NOT NULL
UNION ALL
SELECT COALESCE(r.library_id,r.root_id),r.music_id,a.member_id
  FROM current_external_resource r
  LEFT JOIN catalog_position_external a ON a.instance_id=r.id AND r.continuity_pending=0;

-- Resolve only a unique original on a legacy reference. A later edition
-- sharing the same bytes never acquires the previous edition's selection.
CREATE VIEW catalog_list_entry AS
SELECT lm.*,COALESCE(d.effective_id,lm.music_id) AS effective_id,
       COALESCE(lm.position_member_id,(
            SELECT MIN(p.id) FROM catalog_position_member p
             WHERE p.music_id=COALESCE(d.effective_id,lm.music_id)
               AND (p.reference_id=lm.music_id OR d.basis='legacy')
            HAVING COUNT(*)=1
       )) AS member_id
  FROM list_music lm LEFT JOIN music_identity_redirect d ON d.previous_id=lm.music_id;

CREATE VIEW catalog_library_track AS
SELECT e.library_id,COALESCE(d.effective_id,e.music_id) AS music_id,
       p.id AS member_id,COALESCE(p.position_id,d.effective_id,e.music_id) AS track
  FROM catalog_library_entry e LEFT JOIN music_identity_redirect d ON d.previous_id=e.music_id
  LEFT JOIN catalog_position_member p ON p.id=e.member_id AND p.music_id=COALESCE(d.effective_id,e.music_id);

CREATE VIEW catalog_personal_entry AS
SELECT t.music_id,t.member_id,t.track FROM catalog_library_track t
  JOIN current_library l ON l.id=t.library_id
 WHERE COALESCE(json_extract(l.source,'$.subscription_state'),'Subscribed')='Subscribed'
UNION ALL
SELECT e.effective_id,e.member_id,COALESCE(p.position_id,e.effective_id)
  FROM music_list l JOIN catalog_list_entry e ON e.list_id=l.id
  LEFT JOIN catalog_position_member p ON p.id=e.member_id
 WHERE l.kind='collection' AND l.is_visible=1
   AND l.source_type IN ('explicit','remote_musiclist_snapshot')
   AND COALESCE(json_extract(l.source_data,'$.subscription_state'),'Subscribed')='Subscribed';

-- UI mutations check this transient membership stamp in the write transaction.
-- Persist only the member, not the stamp or a display representative.
CREATE VIEW catalog_track_selection AS
SELECT p.*, (SELECT group_concat(s.id,',' ORDER BY s.id)
               FROM catalog_position_member s WHERE s.position_id=p.position_id) AS members
  FROM catalog_position_member p;

-- Rank the original occurrences only when reading the local Favorites view.
-- Partitioning on list_id keeps the index lookup bounded to the requested list.
CREATE VIEW catalog_liked_entry AS
SELECT e.*,FIRST_VALUE(e.entry_id) OVER (
    PARTITION BY e.list_id,COALESCE(p.position_id,e.effective_id)
    ORDER BY e.sort_order,e.entry_id
) AS representative
FROM catalog_list_entry e LEFT JOIN catalog_position_member p ON p.id=e.member_id;
CREATE VIEW catalog_liked_track AS SELECT * FROM catalog_liked_entry WHERE entry_id=representative;

-- Secondary credits and keys come from the original evidence. Local regrouping
-- can change visible rows, never the original credits offered to a peer.
ALTER TABLE catalog_object_member ADD COLUMN edition_id INTEGER
    REFERENCES catalog_position_member(id) ON DELETE CASCADE;
CREATE INDEX idx_credit_edition ON catalog_object_member(edition_id) WHERE edition_id IS NOT NULL;
CREATE VIEW catalog_alternate_edition AS
 SELECT p.* FROM catalog_position_member p
 WHERE p.id<>(SELECT first.id FROM catalog_position_member first
       WHERE first.music_id=p.music_id ORDER BY first.reference_id=first.music_id DESC, first.id LIMIT 1);

-- Only extra spellings of a single file need keys outside music. Both indexes
-- are rebuilt with the corresponding credits in the same write transaction.
CREATE TABLE catalog_edition_index (
    id INTEGER PRIMARY KEY REFERENCES catalog_position_member(id) ON DELETE CASCADE,
    title_exact_key TEXT NOT NULL,
    title_sort_key TEXT NOT NULL, title_script_bucket INTEGER NOT NULL, title_script_local_key TEXT NOT NULL,
    artist_sort_key TEXT NOT NULL, artist_script_bucket INTEGER NOT NULL, artist_script_local_key TEXT NOT NULL,
    album_sort_key TEXT NOT NULL, album_script_bucket INTEGER NOT NULL, album_script_local_key TEXT NOT NULL,
    album_artist_sort_key TEXT NOT NULL, album_artist_script_bucket INTEGER NOT NULL, album_artist_script_local_key TEXT NOT NULL,
    disc_number INTEGER NOT NULL, track_number INTEGER NOT NULL, artist_letter TEXT NOT NULL
);
CREATE VIRTUAL TABLE catalog_edition_fts USING fts5(
    title_original, artist_original, album_original, album_artist_original,
    title_norm, artist_norm, album_norm, album_artist_norm,
    tokenize="unicode61 remove_diacritics 2", prefix='2 3 4'
);
CREATE TRIGGER catalog_edition_delete AFTER DELETE ON catalog_edition_index BEGIN
    DELETE FROM catalog_edition_fts WHERE rowid=old.id;
END;

-- File sizes and folder counts are physical statistics. A song count can
-- change on a correction alone, without either file entering or leaving.
ALTER TABLE library DROP COLUMN music_count;
CREATE VIEW catalog_library_summary AS
 SELECT l.*, (SELECT COUNT(DISTINCT t.track) FROM catalog_library_track t
              JOIN catalog_music m ON m.id=t.music_id WHERE t.library_id=l.id) AS music_count
 FROM library l;
CREATE VIEW catalog_current_library AS
 SELECT l.* FROM catalog_library_summary l JOIN current_library c ON c.id=l.id;
