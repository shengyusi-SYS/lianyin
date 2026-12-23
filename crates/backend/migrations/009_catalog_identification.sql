ALTER TABLE music ADD COLUMN artist_credit TEXT NOT NULL DEFAULT '{}';
ALTER TABLE music ADD COLUMN release_evidence TEXT NOT NULL DEFAULT '{}';

-- Object references are independent from mutable evidence keys and names.
CREATE TABLE catalog_object (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL CHECK(kind IN ('artist', 'release'))
);
CREATE TABLE catalog_object_key (
    kind TEXT NOT NULL,
    namespace TEXT NOT NULL,
    evidence_key TEXT NOT NULL,
    reliable INTEGER NOT NULL CHECK(reliable IN (0,1)),
    object_id TEXT NOT NULL REFERENCES catalog_object(id),
    PRIMARY KEY(kind, namespace, evidence_key)
);
CREATE INDEX catalog_object_key_target ON catalog_object_key(object_id);
-- Only actually adopted inputs install a basis. It is not an alias or decision log.
CREATE TABLE catalog_adopted_basis (
    music_id TEXT NOT NULL REFERENCES music(id) ON DELETE CASCADE,
    namespace TEXT NOT NULL,
    group_key TEXT NOT NULL CHECK(group_key IN ('artist', 'release')),
    fallback_credit TEXT NOT NULL DEFAULT '[]',
    PRIMARY KEY(music_id, group_key)
);
CREATE TABLE catalog_object_member (
    object_id TEXT NOT NULL REFERENCES catalog_object(id),
    music_id TEXT NOT NULL REFERENCES music(id) ON DELETE CASCADE,
    namespace TEXT NOT NULL,
    role TEXT NOT NULL CHECK(role IN ('track', 'release')),
    position INTEGER NOT NULL DEFAULT 0,
    -- Current adopted member spelling, not a history of object aliases.
    name TEXT NOT NULL,
    exact_key TEXT NOT NULL,
    sort_key TEXT NOT NULL,
    script_bucket INTEGER NOT NULL,
    script_local_key TEXT NOT NULL,
    PRIMARY KEY(object_id, music_id, namespace, role, position)
);
CREATE INDEX catalog_object_member_music ON catalog_object_member(music_id, namespace);
CREATE TABLE catalog_object_successor (
    previous_id TEXT NOT NULL REFERENCES catalog_object(id),
    successor_id TEXT NOT NULL REFERENCES catalog_object(id),
    PRIMARY KEY(previous_id, successor_id)
);
