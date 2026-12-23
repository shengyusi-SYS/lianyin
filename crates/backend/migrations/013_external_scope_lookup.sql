-- Catalog scope checks bind both the root and music identity. Native-path
-- uniqueness cannot serve this lookup: it scans a whole root for every
-- catalog row outside that library and blocks the shared connection.
CREATE INDEX idx_external_resource_root_music
    ON external_resource_instance(root_id, music_id);
