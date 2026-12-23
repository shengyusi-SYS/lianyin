-- A root is one source namespace. Connection secrets live only in JsonStore.
CREATE TABLE external_source_root (
    library_id TEXT PRIMARY KEY REFERENCES library(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK(kind IN ('navidrome', 'web_dav')),
    revision INTEGER NOT NULL DEFAULT 1,
    auto_update INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE external_resource_instance (
    id TEXT PRIMARY KEY,
    root_id TEXT NOT NULL REFERENCES external_source_root(library_id) ON DELETE CASCADE,
    native_id TEXT NOT NULL CHECK(native_id <> ''),
    music_id TEXT NOT NULL REFERENCES music(id) ON DELETE CASCADE,
    revision INTEGER NOT NULL DEFAULT 1,
    version TEXT NOT NULL,
    size INTEGER,
    content_digest TEXT,
    available INTEGER NOT NULL DEFAULT 1,
    UNIQUE(root_id, native_id)
);
CREATE INDEX idx_external_resource_music ON external_resource_instance(music_id);
CREATE INDEX idx_external_resource_digest ON external_resource_instance(content_digest) WHERE content_digest IS NOT NULL;
DROP VIEW catalog_library_scope;
CREATE VIEW catalog_library_scope AS
SELECT library_id, music_id FROM catalog_library_member
UNION ALL SELECT library_id, music_id FROM music_resource_instance WHERE library_id IS NOT NULL AND music_id IS NOT NULL
UNION ALL SELECT root_id, music_id FROM external_resource_instance;
