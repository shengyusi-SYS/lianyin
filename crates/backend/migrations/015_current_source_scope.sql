-- One projection owns confirmed current local membership; history stays intact.
CREATE VIEW current_local_resource AS
SELECT * FROM music_resource_instance
WHERE source_retired=0 AND availability IN ('unknown', 'available');

DROP VIEW catalog_library_scope;
CREATE VIEW catalog_library_scope AS
SELECT member.library_id, member.music_id FROM catalog_library_member member
WHERE NOT EXISTS (SELECT 1 FROM external_source_root root WHERE root.library_id=member.library_id)
UNION ALL SELECT library_id, music_id FROM current_local_resource
WHERE library_id IS NOT NULL AND music_id IS NOT NULL
UNION ALL SELECT root_id, music_id FROM external_resource_instance WHERE available=1;

UPDATE library SET
  music_count=(SELECT COUNT(DISTINCT COALESCE(route.effective_id,scope.music_id))
    FROM catalog_library_scope scope LEFT JOIN music_identity_redirect route ON route.previous_id=scope.music_id
    WHERE scope.library_id=library.id),
  total_size=(SELECT COALESCE(SUM(observed_size),0) FROM current_local_resource WHERE library_id=library.id)
    +(SELECT COALESCE(SUM(size),0) FROM external_resource_instance WHERE root_id=library.id AND available=1);
