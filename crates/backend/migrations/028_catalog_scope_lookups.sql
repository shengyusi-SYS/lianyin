-- Keep the indexed input alongside the resolved ID. A small request can
-- then restrict every UNION branch before applying redirects and positions.
DROP VIEW catalog_library_summary;
DROP VIEW catalog_personal_entry;
DROP VIEW catalog_library_track;

CREATE VIEW catalog_library_track AS
SELECT e.library_id,COALESCE(d.effective_id,e.music_id) AS music_id,
       p.id AS member_id,COALESCE(p.position_id,d.effective_id,e.music_id) AS track,
       e.music_id AS raw_music_id
  FROM catalog_library_entry e LEFT JOIN music_identity_redirect d ON d.previous_id=e.music_id
  LEFT JOIN catalog_position_member p ON p.id=e.member_id AND p.music_id=COALESCE(d.effective_id,e.music_id);

-- Drive eligibility from occurrences. Starting from the few libraries can
-- build a second temporary index over every file for a single page.
CREATE VIEW catalog_personal_entry AS
SELECT t.music_id,t.member_id,t.track,t.raw_music_id FROM catalog_library_track t
  CROSS JOIN current_library l ON l.id=t.library_id
 WHERE COALESCE(json_extract(l.source,'$.subscription_state'),'Subscribed')='Subscribed'
UNION ALL
SELECT e.effective_id,e.member_id,COALESCE(p.position_id,e.effective_id),e.music_id
  FROM music_list l JOIN catalog_list_entry e ON e.list_id=l.id
  LEFT JOIN catalog_position_member p ON p.id=e.member_id
 WHERE l.kind='collection' AND l.is_visible=1
   AND l.source_type IN ('explicit','remote_musiclist_snapshot')
   AND COALESCE(json_extract(l.source_data,'$.subscription_state'),'Subscribed')='Subscribed';

-- Count from the library's occurrences. Starting with catalog_music can
-- compare every file with every member of the same library after ANALYZE.
CREATE VIEW catalog_library_summary AS
 SELECT l.*, (SELECT COUNT(DISTINCT t.track) FROM catalog_library_track t
              CROSS JOIN catalog_music m ON m.id=t.music_id WHERE t.library_id=l.id) AS music_count
 FROM library l;
