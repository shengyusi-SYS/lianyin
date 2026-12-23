-- A mount is a local management choice. Old folders and explicit overrides keep their values.
ALTER TABLE library ADD COLUMN network_mount INTEGER NOT NULL DEFAULT 0 CHECK(network_mount IN (0,1));

DROP VIEW library_scan_policy;
CREATE VIEW library_root_policy AS
SELECT l.id AS root_library_id,
       COALESCE(l.basic_mode,l.network_mount OR l.source IS NOT NULL OR EXISTS(SELECT 1 FROM external_source_root e WHERE e.library_id=l.id)) AS basic_mode,
       l.auto_watch,
       l.source IS NULL AND NOT EXISTS(SELECT 1 FROM external_source_root e WHERE e.library_id=l.id) AS is_local,
       l.network_mount AND NOT l.is_default AS network_mount,
       l.is_default
FROM library l WHERE l.parent_id IS NULL;

-- Bulk discovery walks each tree once.
CREATE VIEW library_scan_policy AS
WITH RECURSIVE scope(library_id,root_library_id,basic_mode,auto_watch,is_local,network_mount) AS (
    SELECT root_library_id,root_library_id,basic_mode,auto_watch,is_local,network_mount
    FROM library_root_policy
    UNION ALL
    SELECT child.id,scope.root_library_id,scope.basic_mode,scope.auto_watch,scope.is_local,scope.network_mount
    FROM library child JOIN scope ON child.parent_id=scope.library_id
)
SELECT * FROM scope;

-- A point lookup follows only this folder's ancestry. No file-to-root index to maintain.
CREATE VIEW library_file_root AS
SELECT d.id AS library_id, (
    WITH RECURSIVE lineage(id,parent_id) AS (
        SELECT d.id,d.parent_id
        UNION ALL
        SELECT l.id,l.parent_id FROM lineage a JOIN library l ON l.id=a.parent_id
    )
    SELECT id FROM lineage WHERE parent_id IS NULL
) AS root_library_id FROM library d;
