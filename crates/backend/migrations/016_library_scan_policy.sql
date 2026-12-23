-- Roots own optional overrides; source facts determine defaults without duplicating them.
ALTER TABLE library ADD COLUMN basic_mode INTEGER CHECK (basic_mode IS NULL OR basic_mode IN (0,1));
ALTER TABLE library ADD COLUMN auto_watch INTEGER NOT NULL DEFAULT 1 CHECK (auto_watch IN (0,1));
ALTER TABLE music_resource_instance ADD COLUMN hash_requested_revision INTEGER;

CREATE VIEW library_scan_policy AS
WITH RECURSIVE scope(library_id,root_library_id,basic_mode,auto_watch,is_local) AS (
    SELECT l.id,l.id,
        COALESCE(l.basic_mode,l.source IS NOT NULL OR EXISTS(SELECT 1 FROM external_source_root e WHERE e.library_id=l.id)),
        l.auto_watch,
        l.source IS NULL AND NOT EXISTS(SELECT 1 FROM external_source_root e WHERE e.library_id=l.id)
    FROM library l WHERE l.parent_id IS NULL
    UNION ALL
    SELECT child.id,scope.root_library_id,scope.basic_mode,scope.auto_watch,scope.is_local
    FROM library child JOIN scope ON child.parent_id=scope.library_id
)
SELECT * FROM scope;
