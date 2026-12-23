-- Directory identity is independent of the root's connection/read identity.
CREATE TABLE external_library_directory (
    library_id TEXT PRIMARY KEY REFERENCES library(id) ON DELETE CASCADE,
    root_id TEXT NOT NULL REFERENCES external_source_root(library_id) ON DELETE CASCADE,
    href TEXT NOT NULL,
    observation TEXT NOT NULL DEFAULT 'unknown' CHECK(observation IN ('unknown','present','missing')),
    UNIQUE(root_id,href)
);
ALTER TABLE external_resource_instance ADD COLUMN library_id TEXT REFERENCES library(id) ON DELETE CASCADE;
UPDATE external_resource_instance SET library_id=root_id;
CREATE INDEX idx_external_resource_library ON external_resource_instance(library_id,available,music_id);

-- Source classification derives from the existing root policy, including hidden nodes.
CREATE VIEW external_library_scope AS
SELECT policy.library_id,root.library_id AS root_id,root.kind,root.auto_update
FROM library_scan_policy policy JOIN external_source_root root ON root.library_id=policy.root_library_id;

CREATE VIEW current_library AS
WITH RECURSIVE visible(id) AS (
    SELECT id FROM library WHERE parent_id IS NULL
    UNION ALL
    SELECT child.id FROM library child JOIN visible parent ON child.parent_id=parent.id
    LEFT JOIN external_library_directory directory ON directory.library_id=child.id
    WHERE COALESCE(directory.observation,'unknown')<>'missing'
)
SELECT library.* FROM library JOIN visible ON visible.id=library.id;

CREATE VIEW current_external_resource AS
SELECT resource.* FROM external_resource_instance resource
JOIN current_library library ON library.id=COALESCE(resource.library_id,resource.root_id)
WHERE resource.available=1;

DROP VIEW catalog_library_scope;
CREATE VIEW catalog_library_scope AS
SELECT member.library_id,member.music_id FROM catalog_library_member member
WHERE NOT EXISTS(SELECT 1 FROM external_library_scope scope WHERE scope.library_id=member.library_id)
UNION ALL SELECT resource.library_id,resource.music_id FROM current_local_resource resource
JOIN current_library library ON library.id=resource.library_id WHERE resource.music_id IS NOT NULL
-- Keep direct membership indexable; nullable pre-admission rows retain root fallback.
UNION ALL SELECT library_id,music_id FROM current_external_resource WHERE library_id IS NOT NULL
UNION ALL SELECT root_id,music_id FROM current_external_resource WHERE library_id IS NULL;
