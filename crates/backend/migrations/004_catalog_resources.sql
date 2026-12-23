-- Legacy music.hash remains a metadata fingerprint, never a content identity.
DROP INDEX idx_music_hash_canonical;
CREATE INDEX idx_music_legacy_hash ON music(hash) WHERE hash <> '';

-- Derived library statistics now belong to resource membership, not catalog rows.
DROP TRIGGER trg_music_insert;
DROP TRIGGER trg_music_delete;
DROP TRIGGER trg_music_update_library;
UPDATE library SET music_count = 0, total_size = 0;

CREATE TABLE file_content_identity (
    algorithm TEXT NOT NULL CHECK (algorithm = 'blake3'),
    digest TEXT NOT NULL CHECK (length(digest) = 64 AND digest NOT GLOB '*[^0-9a-f]*'),
    music_id TEXT UNIQUE REFERENCES music(id) ON DELETE SET NULL,
    PRIMARY KEY (algorithm, digest)
);

CREATE TABLE music_resource_instance (
    id TEXT PRIMARY KEY,
    music_id TEXT REFERENCES music(id) ON DELETE SET NULL,
    legacy_music_id TEXT REFERENCES music(id) ON DELETE SET NULL,
    local_path TEXT NOT NULL UNIQUE CHECK (local_path <> ''),
    library_id TEXT REFERENCES library(id) ON DELETE SET NULL,
    observation_revision INTEGER NOT NULL DEFAULT 1 CHECK (observation_revision > 0),
    observed_size INTEGER NOT NULL CHECK (observed_size >= 0),
    modified_ns INTEGER CHECK (modified_ns >= 0),
    content_algorithm TEXT,
    content_digest TEXT,
    hash_state TEXT NOT NULL DEFAULT 'pending' CHECK (hash_state IN ('pending', 'in_progress', 'completed', 'failed')),
    availability TEXT NOT NULL DEFAULT 'unknown' CHECK (availability IN ('unknown', 'available', 'missing', 'unavailable')),
    retention TEXT NOT NULL DEFAULT 'managed' CHECK (retention IN ('managed', 'cache', 'solidified', 'downloaded')),
    CHECK ((content_algorithm IS NULL) = (content_digest IS NULL)),
    FOREIGN KEY (content_algorithm, content_digest) REFERENCES file_content_identity(algorithm, digest) ON DELETE SET NULL
);
CREATE INDEX idx_resource_music ON music_resource_instance(music_id);
CREATE INDEX idx_resource_legacy_music ON music_resource_instance(legacy_music_id);
CREATE INDEX idx_resource_library ON music_resource_instance(library_id, music_id);
CREATE INDEX idx_resource_content ON music_resource_instance(content_algorithm, content_digest);
CREATE INDEX idx_resource_hash_work ON music_resource_instance(hash_state, availability, id);

-- A peer's catalog locator does not prove a physical instance or its count.
CREATE TABLE music_source_locator (
    endpoint_id TEXT NOT NULL CHECK (endpoint_id <> ''),
    remote_music_id TEXT NOT NULL,
    music_id TEXT NOT NULL REFERENCES music(id) ON DELETE CASCADE,
    content_algorithm TEXT,
    content_digest TEXT,
    CHECK ((content_algorithm IS NULL) = (content_digest IS NULL)),
    PRIMARY KEY (endpoint_id, remote_music_id)
);
CREATE INDEX idx_source_locator_music ON music_source_locator(music_id);
CREATE INDEX idx_source_locator_content ON music_source_locator(content_algorithm, content_digest);

CREATE TABLE music_remote_alias (
    endpoint_id TEXT NOT NULL CHECK (endpoint_id <> ''),
    remote_music_id TEXT NOT NULL,
    music_id TEXT NOT NULL REFERENCES music(id) ON DELETE CASCADE,
    PRIMARY KEY (endpoint_id, remote_music_id)
);
CREATE INDEX idx_music_remote_alias_music ON music_remote_alias(music_id);

CREATE TABLE music_identity_redirect (
    previous_id TEXT PRIMARY KEY REFERENCES music(id) ON DELETE CASCADE,
    effective_id TEXT NOT NULL REFERENCES music(id) ON DELETE RESTRICT,
    basis TEXT NOT NULL CHECK (basis IN ('legacy', 'content')),
    CHECK (previous_id <> effective_id)
);
CREATE INDEX idx_music_redirect_effective ON music_identity_redirect(effective_id);

CREATE VIEW catalog_music AS
SELECT music.rowid AS rowid, music.* FROM music
WHERE NOT EXISTS (SELECT 1 FROM music_identity_redirect route WHERE route.previous_id = music.id);

CREATE VIEW music_resource_scope AS
SELECT instance.*, COALESCE(route.effective_id, instance.music_id) AS resolved_music_id
FROM music_resource_instance instance
LEFT JOIN music_identity_redirect route ON route.previous_id = instance.music_id;
