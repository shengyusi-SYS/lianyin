-- Catalog membership does not imply a local audio file or readability.
CREATE TABLE catalog_library_member (
    library_id TEXT NOT NULL REFERENCES library(id) ON DELETE CASCADE,
    music_id TEXT NOT NULL REFERENCES music(id) ON DELETE CASCADE,
    PRIMARY KEY (library_id, music_id)
);
CREATE INDEX idx_catalog_member_music ON catalog_library_member(music_id);

-- Only the old explicit remote-library affiliation is migration evidence.
-- Never restore retired local affiliations from music's legacy columns.
INSERT INTO catalog_library_member(library_id, music_id)
SELECT m.library_id, m.id FROM music m JOIN library l ON l.id = m.library_id
WHERE l.source IS NOT NULL
  AND EXISTS(SELECT 1 FROM music_source_locator source WHERE source.music_id = m.id)
  AND NOT EXISTS(SELECT 1 FROM music_resource_instance r WHERE r.music_id = m.id OR r.legacy_music_id = m.id);

-- Raw relationships remain indexed and retain their original references.
-- Consumers resolve and deduplicate for catalog display, not for audio identity.
CREATE VIEW catalog_library_scope AS
SELECT library_id, music_id FROM catalog_library_member
UNION ALL
SELECT library_id, music_id FROM music_resource_instance
WHERE library_id IS NOT NULL AND music_id IS NOT NULL;

CREATE TABLE music_metadata_decision (
    music_id TEXT NOT NULL REFERENCES music(id) ON DELETE CASCADE,
    endpoint_id TEXT NOT NULL CHECK (endpoint_id <> ''),
    remote_music_id TEXT NOT NULL,
    group_key TEXT NOT NULL,
    input_digest TEXT NOT NULL,
    PRIMARY KEY (music_id, endpoint_id, remote_music_id, group_key)
);

-- Counts describe the adopted local scope. Bytes still belong only to instances.
UPDATE library SET
    music_count = (
        SELECT COUNT(DISTINCT COALESCE(route.effective_id, scope.music_id))
        FROM catalog_library_scope scope
        LEFT JOIN music_identity_redirect route ON route.previous_id = scope.music_id
        WHERE scope.library_id = library.id
    ),
    total_size = (
        SELECT COALESCE(SUM(r.observed_size), 0) FROM music_resource_instance r
        WHERE r.library_id = library.id
    );
