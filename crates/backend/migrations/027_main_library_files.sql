-- A directory identifies a file's location. Only its root owns the main-library setting.
CREATE VIEW current_main_library_file AS
SELECT r.id, r.content_algorithm, r.content_digest, l.enabled AS root_enabled
  FROM current_local_resource r
  JOIN library_file_root f ON f.library_id = r.library_id
  JOIN library l ON l.id = f.root_library_id
 WHERE l.is_default = 1 AND r.retention <> 'cache' AND r.continuity_pending = 0;
