-- A row represents an original observation, not a copy of a file or a global song.
-- Never recycle a handle retained by an open detail window.
CREATE TABLE catalog_position_member (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    issuer TEXT NOT NULL,
    original_id TEXT NOT NULL,
    reference_id TEXT NOT NULL,
    music_id TEXT NOT NULL REFERENCES music(id) ON DELETE CASCADE,
    evidence TEXT NOT NULL,
    revision INTEGER NOT NULL,
    track_key TEXT,
    tags_key TEXT,
    position_id INTEGER,
    -- A local correction references an original anchor, never a publisher's grouping.
    manual_anchor INTEGER,
    UNIQUE(issuer, original_id, music_id)
);
CREATE INDEX idx_position_reference ON catalog_position_member(reference_id);
CREATE INDEX idx_position_music ON catalog_position_member(music_id);
CREATE INDEX idx_position_track ON catalog_position_member(track_key) WHERE track_key IS NOT NULL;
CREATE INDEX idx_position_tags ON catalog_position_member(tags_key) WHERE tags_key IS NOT NULL;
CREATE INDEX idx_position_group ON catalog_position_member(position_id);
CREATE INDEX idx_position_manual ON catalog_position_member(manual_anchor) WHERE manual_anchor IS NOT NULL;

-- Paths are owned by existing instances and locators. Resolving an identity
-- must not grant one library all the positions of another copy.
CREATE TABLE catalog_position_local (
    instance_id TEXT NOT NULL REFERENCES music_resource_instance(id) ON DELETE CASCADE,
    member_id INTEGER NOT NULL REFERENCES catalog_position_member(id) ON DELETE CASCADE,
    PRIMARY KEY(instance_id, member_id)
);
CREATE INDEX idx_position_local_member ON catalog_position_local(member_id);
CREATE TABLE catalog_position_external (
    instance_id TEXT PRIMARY KEY REFERENCES external_resource_instance(id) ON DELETE CASCADE ON UPDATE CASCADE,
    member_id INTEGER NOT NULL REFERENCES catalog_position_member(id) ON DELETE CASCADE
);
CREATE INDEX idx_position_external_member ON catalog_position_external(member_id);
CREATE TABLE catalog_position_remote (
    endpoint_id TEXT NOT NULL,
    remote_music_id TEXT NOT NULL,
    member_id INTEGER NOT NULL REFERENCES catalog_position_member(id) ON DELETE CASCADE,
    PRIMARY KEY(endpoint_id, remote_music_id, member_id),
    FOREIGN KEY(endpoint_id, remote_music_id)
        REFERENCES music_source_locator(endpoint_id, remote_music_id) ON DELETE CASCADE
);
CREATE INDEX idx_position_remote_member ON catalog_position_remote(member_id);

-- Only a successful subscription inventory may remove earlier members.
CREATE TABLE catalog_position_library (
    library_id TEXT NOT NULL,
    music_id TEXT NOT NULL,
    member_id INTEGER NOT NULL REFERENCES catalog_position_member(id) ON DELETE CASCADE,
    PRIMARY KEY(library_id, music_id, member_id),
    FOREIGN KEY(library_id, music_id)
        REFERENCES catalog_library_member(library_id, music_id) ON DELETE CASCADE
);
CREATE INDEX idx_position_library_member ON catalog_position_library(member_id);
CREATE VIEW catalog_position_scope AS
    SELECT r.library_id, p.member_id FROM catalog_position_local p
    JOIN current_local_resource r ON r.id=p.instance_id JOIN current_library l ON l.id=r.library_id
    WHERE r.retention<>'cache' AND r.music_id IS NOT NULL AND r.continuity_pending=0
    UNION ALL
    SELECT COALESCE(r.library_id,r.root_id), p.member_id FROM catalog_position_external p
    JOIN current_external_resource r ON r.id=p.instance_id WHERE r.continuity_pending=0
    UNION ALL
    SELECT library_id, member_id FROM catalog_position_library;

-- Only pre-upgrade rows are eligible. New observations use the write path.
CREATE TABLE catalog_position_backfill (
    last_row INTEGER NOT NULL,
    through_row INTEGER NOT NULL
);
INSERT INTO catalog_position_backfill
    SELECT 0, MAX(rowid) FROM music HAVING MAX(rowid) IS NOT NULL;
