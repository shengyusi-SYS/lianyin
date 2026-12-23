ALTER TABLE music ADD COLUMN queue_only INTEGER NOT NULL DEFAULT 0;

DROP VIEW catalog_music;
CREATE VIEW catalog_music AS
SELECT music.rowid AS rowid, music.* FROM music
WHERE music.queue_only = 0
  AND NOT EXISTS (SELECT 1 FROM music_identity_redirect route WHERE route.previous_id = music.id);
