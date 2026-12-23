-- Maintenance follows how catalog data was formed, never a later local copy.
CREATE TABLE music_metadata_maintenance (
    music_id TEXT PRIMARY KEY NOT NULL REFERENCES music(id) ON DELETE CASCADE,
    file_maintained INTEGER NOT NULL CHECK (file_maintained IN (0, 1)),
    group_policy TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(group_policy) AND json_type(group_policy) = 'object'),
    title_is_fallback INTEGER NOT NULL DEFAULT 0 CHECK (title_is_fallback IN (0, 1))
);

-- Older releases have no field-level adoption or editing evidence. Keep their
-- values; only an original managed local resource establishes file maintenance.
-- Cached/solidified/downloaded copies and unknown provenance remain independent.
INSERT INTO music_metadata_maintenance(music_id, file_maintained)
SELECT m.id, CASE WHEN m.origin_type = 'Local' AND EXISTS (
    SELECT 1 FROM music_resource_instance r WHERE r.music_id = m.id AND r.retention = 'managed'
) THEN 1 ELSE 0 END FROM music m;
