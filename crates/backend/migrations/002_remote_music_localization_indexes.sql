-- 002_remote_music_localization_indexes.sql: 远程音乐本地化写入后聚合索引

CREATE INDEX idx_music_artist_avatar ON music(artist);
