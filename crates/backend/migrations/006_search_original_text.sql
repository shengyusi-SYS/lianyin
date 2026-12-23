-- Derived search data only: preserve catalog identities, resources and references.
DROP TRIGGER music_fts_ai;
DROP TRIGGER music_fts_ad;
DROP TRIGGER music_fts_au;
DROP TABLE music_fts;

ALTER TABLE music ADD COLUMN title_original TEXT NOT NULL DEFAULT '';
ALTER TABLE music ADD COLUMN artist_original TEXT NOT NULL DEFAULT '';
ALTER TABLE music ADD COLUMN album_original TEXT NOT NULL DEFAULT '';
ALTER TABLE music ADD COLUMN album_artist_original TEXT NOT NULL DEFAULT '';

CREATE VIRTUAL TABLE music_fts USING fts5(
    title_original, artist_original, album_original, album_artist_original,
    title_norm, artist_norm, album_norm, album_artist_norm,
    content=music,
    content_rowid=rowid,
    tokenize="unicode61 remove_diacritics 2",
    prefix='2 3 4'
);
-- The same-transaction Rust hook fills the derived columns, then installs the
-- shared triggers and rebuilds the index. Failure rolls back the entire migration.
