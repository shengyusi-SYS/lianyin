-- A file reference can identify a position without identifying an issuer.
-- Keep the original member nullable. A legacy display redirect retains its
-- old Favorites identity but is not evidence of byte equality or a grant.
CREATE VIEW catalog_reference AS
SELECT m.id AS raw_music_id,COALESCE(d.effective_id,m.id) AS music_id,d.basis,
       (SELECT MIN(p.id) FROM catalog_position_member p
         WHERE p.reference_id=m.id AND p.music_id=COALESCE(d.effective_id,m.id)
         HAVING COUNT(*)=1) AS member_id,
       COALESCE(
          (SELECT MIN(p.position_id) FROM catalog_position_member p
            WHERE p.reference_id=CASE WHEN d.basis='legacy' THEN d.effective_id ELSE m.id END
              AND p.music_id=COALESCE(d.effective_id,m.id)
            HAVING MIN(p.position_id)=MAX(p.position_id)),
          CASE WHEN d.basis IS NOT 'legacy' THEN
            (SELECT MIN(p.position_id) FROM file_content_identity f
              CROSS JOIN catalog_position_member p ON p.music_id=f.music_id
              WHERE f.music_id=COALESCE(d.effective_id,m.id)
              HAVING MIN(p.position_id)=MAX(p.position_id)) END,
          d.effective_id,m.id) AS track
  FROM music m LEFT JOIN music_identity_redirect d ON d.previous_id=m.id;

-- Learning the origin of an old reference can grow a group even if the
-- observed member ids stayed put. Include just the references of this
-- position's files in the transient stamp, never in a saved selection.
DROP VIEW catalog_track_selection;
CREATE VIEW catalog_track_selection AS
SELECT p.*,
       (SELECT group_concat(s.id,',' ORDER BY s.id)
          FROM catalog_position_member s WHERE s.position_id=p.position_id) ||
       (SELECT json_group_array(r.raw_music_id ORDER BY r.raw_music_id)
          FROM catalog_reference r
         WHERE r.raw_music_id IN (
               SELECT s.music_id FROM catalog_position_member s WHERE s.position_id=p.position_id
               UNION ALL
               SELECT d.previous_id FROM catalog_position_member s
                 CROSS JOIN music_identity_redirect d ON d.effective_id=s.music_id
                WHERE s.position_id=p.position_id)
           AND r.track=p.position_id) AS members
  FROM catalog_position_member p;

DROP VIEW catalog_current_library;
DROP VIEW catalog_library_summary;
DROP VIEW catalog_personal_entry;
DROP VIEW catalog_liked_track;
DROP VIEW catalog_liked_entry;
DROP VIEW catalog_list_entry;
DROP VIEW catalog_library_track;

CREATE VIEW catalog_list_entry AS
-- A queue can outlive its metadata. Resolve an unbound row by indexed
-- probes so a single entry never materializes the entire catalog.
SELECT lm.*,COALESCE(d.effective_id,lm.music_id) AS effective_id,d.basis AS route_basis,
       COALESCE(p.id,(SELECT r.member_id FROM catalog_reference r WHERE r.raw_music_id=lm.music_id)) AS member_id,
       COALESCE(p.position_id,(SELECT r.track FROM catalog_reference r WHERE r.raw_music_id=lm.music_id),lm.music_id) AS track
  FROM list_music lm LEFT JOIN music_identity_redirect d ON d.previous_id=lm.music_id
  LEFT JOIN catalog_position_member p ON p.id=lm.position_member_id AND p.music_id=COALESCE(d.effective_id,lm.music_id);

CREATE VIEW catalog_liked_entry AS
SELECT e.*,FIRST_VALUE(e.entry_id) OVER (
    PARTITION BY e.list_id,e.track ORDER BY e.sort_order,e.entry_id
) AS representative FROM catalog_list_entry e;
CREATE VIEW catalog_liked_track AS SELECT * FROM catalog_liked_entry WHERE entry_id=representative;

-- Keep the indexed raw id on each occurrence. The public scope continues
-- to use catalog_library_entry directly, without the local fallback.
CREATE VIEW catalog_library_track AS
SELECT e.library_id,r.music_id,COALESCE(p.id,r.member_id) AS member_id,
       COALESCE(p.position_id,r.track) AS track,e.music_id AS raw_music_id
  FROM catalog_library_entry e CROSS JOIN catalog_reference r ON r.raw_music_id=e.music_id
  LEFT JOIN catalog_position_member p ON p.id=e.member_id AND p.music_id=r.music_id;

CREATE VIEW catalog_direct_entry AS
SELECT r.music_id,a.member_id FROM current_local_resource r
  LEFT JOIN catalog_position_local a ON a.instance_id=r.id AND r.continuity_pending=0
UNION ALL
SELECT r.music_id,a.member_id FROM current_external_resource r
  LEFT JOIN catalog_position_external a ON a.instance_id=r.id AND r.continuity_pending=0
 WHERE r.available=1;

-- Both a search hit and a candidate for the unfiltered page can probe by
-- raw id. Direct entries already cover local and external files. Expanding
-- catalog_library_entry here also builds an index of every file in the library.
CREATE VIEW catalog_unresolved AS
SELECT r.raw_music_id,r.music_id FROM catalog_reference r
WHERE r.track=r.music_id AND EXISTS(
    SELECT 1 FROM list_music WHERE music_id=r.raw_music_id AND position_member_id IS NULL
    UNION ALL
    SELECT 1 FROM catalog_library_member l WHERE l.music_id=r.raw_music_id
      AND NOT EXISTS(SELECT 1 FROM external_library_scope s WHERE s.library_id=l.library_id)
      AND NOT EXISTS(SELECT 1 FROM catalog_position_library a WHERE a.library_id=l.library_id AND a.music_id=l.music_id)
    UNION ALL SELECT 1 FROM catalog_direct_entry WHERE music_id=r.raw_music_id AND member_id IS NULL
);

CREATE VIEW catalog_personal_entry AS
SELECT t.music_id,t.member_id,t.track,t.raw_music_id FROM catalog_library_track t
  CROSS JOIN current_library l ON l.id=t.library_id
 WHERE COALESCE(json_extract(l.source,'$.subscription_state'),'Subscribed')='Subscribed'
UNION ALL
SELECT e.effective_id,e.member_id,e.track,e.music_id
  FROM music_list l JOIN catalog_list_entry e ON e.list_id=l.id
 WHERE l.kind='collection' AND l.is_visible=1
   AND l.source_type IN ('explicit','remote_musiclist_snapshot')
   AND COALESCE(json_extract(l.source_data,'$.subscription_state'),'Subscribed')='Subscribed';

CREATE VIEW catalog_library_summary AS
 SELECT l.*, (SELECT COUNT(DISTINCT t.track) FROM catalog_library_track t
              CROSS JOIN catalog_music m ON m.id=t.music_id WHERE t.library_id=l.id) AS music_count
 FROM library l;
CREATE VIEW catalog_current_library AS
 SELECT l.* FROM catalog_library_summary l JOIN current_library c ON c.id=l.id;
