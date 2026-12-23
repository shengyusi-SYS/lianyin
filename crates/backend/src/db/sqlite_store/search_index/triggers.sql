DROP TRIGGER IF EXISTS music_fts_ai;
DROP TRIGGER IF EXISTS music_fts_ad;
DROP TRIGGER IF EXISTS music_fts_au;

CREATE TRIGGER music_fts_ai AFTER INSERT ON music BEGIN
    INSERT INTO music_fts(rowid, title_original, artist_original, album_original, album_artist_original,
                          title_norm, artist_norm, album_norm, album_artist_norm)
    VALUES (new.rowid, new.title_original, new.artist_original, new.album_original, new.album_artist_original,
            new.title_norm, new.artist_norm, new.album_norm, new.album_artist_norm);
END;

CREATE TRIGGER music_fts_ad AFTER DELETE ON music BEGIN
    INSERT INTO music_fts(music_fts, rowid, title_original, artist_original, album_original, album_artist_original,
                          title_norm, artist_norm, album_norm, album_artist_norm)
    VALUES ('delete', old.rowid, old.title_original, old.artist_original, old.album_original, old.album_artist_original,
            old.title_norm, old.artist_norm, old.album_norm, old.album_artist_norm);
END;

CREATE TRIGGER music_fts_au AFTER UPDATE OF title_original, artist_original, album_original, album_artist_original,
                                          title_norm, artist_norm, album_norm, album_artist_norm ON music BEGIN
    INSERT INTO music_fts(music_fts, rowid, title_original, artist_original, album_original, album_artist_original,
                          title_norm, artist_norm, album_norm, album_artist_norm)
    VALUES ('delete', old.rowid, old.title_original, old.artist_original, old.album_original, old.album_artist_original,
            old.title_norm, old.artist_norm, old.album_norm, old.album_artist_norm);
    INSERT INTO music_fts(rowid, title_original, artist_original, album_original, album_artist_original,
                          title_norm, artist_norm, album_norm, album_artist_norm)
    VALUES (new.rowid, new.title_original, new.artist_original, new.album_original, new.album_artist_original,
            new.title_norm, new.artist_norm, new.album_norm, new.album_artist_norm);
END;
